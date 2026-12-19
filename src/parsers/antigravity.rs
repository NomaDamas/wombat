use crate::mirror::{safe_component, short_sha256};
use crate::model::{
    AgentKind, ParsedSession, Role, SourceCandidate, SourceOffset, Turn, is_ephemeral_temp_cwd,
};
use crate::parsers::{
    ParseOptions, ParseOutcome, build_file_item_key, file_version_token, open_jsonl_reader,
    open_live_sqlite, push_turn_dedup, strip_injected_system_blocks,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
struct SummaryMeta {
    title: Option<String>,
    cwd: Option<String>,
    parent_conversation_id: Option<String>,
    nesting_depth: i64,
    last_modified_time: Option<String>,
}

#[derive(Deserialize)]
struct DialogueStep {
    #[serde(rename = "type")]
    step_type: Option<String>,
    created_at: Option<String>,
    content: Option<String>,
}

#[derive(Deserialize)]
struct StepHeaderOnly {
    #[serde(rename = "type")]
    step_type: Option<String>,
    created_at: Option<String>,
}

pub fn discover(root: &Path, _opts: &ParseOptions) -> Result<Vec<SourceCandidate>> {
    let mut out = Vec::new();
    if root.is_file() {
        let Ok(version) = file_version_token(root) else {
            return Ok(out);
        };
        let sid = session_id_from_transcript_path(root);
        out.push(SourceCandidate {
            agent: AgentKind::Antigravity,
            item_key: build_file_item_key(AgentKind::Antigravity, root),
            version,
            source_path: root.to_string_lossy().into_owned(),
            fs_path: root.to_path_buf(),
            inner_id: sid,
        });
        return Ok(out);
    }

    let (store_root, session_dirs) = locate_session_dirs(root);
    let summary_map = store_root
        .as_deref()
        .map(load_summary_meta_map)
        .unwrap_or_default();

    for dir in session_dirs {
        let Some(transcript) = pick_transcript_file(&dir) else {
            continue;
        };
        let Ok(file_ver) = file_version_token(&transcript) else {
            continue;
        };
        let sid = dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let version = match sid
            .as_deref()
            .and_then(|id| summary_map.get(id))
            .and_then(|m| m.last_modified_time.as_deref())
            .filter(|s| !s.is_empty())
        {
            Some(ts) => format!("{file_ver}:{ts}"),
            None => file_ver,
        };
        out.push(SourceCandidate {
            agent: AgentKind::Antigravity,
            item_key: build_file_item_key(AgentKind::Antigravity, &transcript),
            version,
            source_path: transcript.to_string_lossy().into_owned(),
            fs_path: transcript,
            inner_id: sid,
        });
    }
    Ok(out)
}

fn locate_session_dirs(root: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    if root.join(".system_generated").join("logs").is_dir() {
        let store = root
            .parent()
            .filter(|p| p.file_name().and_then(|s| s.to_str()) == Some("brain"))
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        return (store, vec![root.to_path_buf()]);
    }

    let (store, brain_dir) = if root.join("brain").is_dir() {
        (Some(root.to_path_buf()), root.join("brain"))
    } else if root.file_name().and_then(|s| s.to_str()) == Some("brain") {
        (root.parent().map(Path::to_path_buf), root.to_path_buf())
    } else {
        (None, root.to_path_buf())
    };

    let Ok(entries) = std::fs::read_dir(&brain_dir) else {
        return (store, Vec::new());
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join(".system_generated").join("logs").is_dir())
        .collect();
    dirs.sort();
    (store, dirs)
}

fn pick_transcript_file(session_dir: &Path) -> Option<PathBuf> {
    let logs = session_dir.join(".system_generated").join("logs");
    let full = logs.join("transcript_full.jsonl");
    if full.is_file() {
        return Some(full);
    }
    let compact = logs.join("transcript.jsonl");
    if compact.is_file() {
        return Some(compact);
    }
    None
}

fn session_id_from_transcript_path(path: &Path) -> Option<String> {
    let logs = path.parent()?;
    if logs.file_name().and_then(|s| s.to_str()) != Some("logs") {
        return None;
    }
    let sys_gen = logs.parent()?;
    if sys_gen.file_name().and_then(|s| s.to_str()) != Some(".system_generated") {
        return None;
    }
    let sid_dir = sys_gen.parent()?;
    sid_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn store_root_from_transcript_path(path: &Path) -> Option<PathBuf> {
    let logs = path.parent()?;
    if logs.file_name().and_then(|s| s.to_str()) != Some("logs") {
        return None;
    }
    let sys_gen = logs.parent()?;
    if sys_gen.file_name().and_then(|s| s.to_str()) != Some(".system_generated") {
        return None;
    }
    let sid_dir = sys_gen.parent()?;
    let brain = sid_dir.parent()?;
    if brain.file_name().and_then(|s| s.to_str()) != Some("brain") {
        return None;
    }
    brain.parent().map(Path::to_path_buf)
}

fn load_summary_meta_map(store_root: &Path) -> HashMap<String, SummaryMeta> {
    let db_path = store_root.join("conversation_summaries.db");
    let mut out = HashMap::new();
    if !db_path.is_file() {
        return out;
    }
    let Ok(conn) = open_live_sqlite(&db_path) else {
        return out;
    };
    let _ = read_all_summaries(&conn, &mut out);
    out
}

fn read_all_summaries(
    conn: &Connection,
    out: &mut HashMap<String, SummaryMeta>,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, parent_conversation_id,
                COALESCE(nesting_depth, 0), COALESCE(CAST(last_modified_time AS TEXT), '')
         FROM conversation_summaries",
    )?;
    let rows = stmt.query_map(params![], |r| {
        let cid: String = r.get(0)?;
        let title: Option<String> = r.get(1)?;
        let workspace_uris: Option<String> = r.get(2)?;
        let parent: Option<String> = r.get(3)?;
        let depth: i64 = r.get(4)?;
        let modified: Option<String> = r.get(5)?;
        Ok((
            cid,
            SummaryMeta {
                title: normalize_opt_str(title),
                cwd: workspace_uris.as_deref().and_then(first_workspace_path),
                parent_conversation_id: normalize_opt_str(parent),
                nesting_depth: depth,
                last_modified_time: normalize_opt_str(modified),
            },
        ))
    })?;
    for row in rows {
        let (cid, meta) = row?;
        out.insert(cid, meta);
    }
    Ok(())
}

fn load_session_meta(store_root: &Path, session_id: &str) -> SummaryMeta {
    let mut meta = SummaryMeta::default();
    let db_path = store_root.join("conversation_summaries.db");
    if db_path.is_file()
        && let Ok(conn) = open_live_sqlite(&db_path)
    {
        if let Ok(Some(row_meta)) = query_one_summary(&conn, session_id) {
            meta = row_meta;
        }
        if meta.parent_conversation_id.is_none()
            && let Ok(Some(pid)) = conn
                .query_row(
                    "SELECT parent_id FROM conversation_parents WHERE conversation_id = ?1",
                    params![session_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
        {
            meta.parent_conversation_id = normalize_opt_str(Some(pid));
        }
    }
    if meta.parent_conversation_id.is_none()
        && meta.nesting_depth == 0
        && has_conversation_parent_ref(store_root, session_id)
    {
        meta.nesting_depth = 1;
    }
    meta
}

fn query_one_summary(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<SummaryMeta>> {
    conn.query_row(
        "SELECT title, workspace_uris, parent_conversation_id,
                COALESCE(nesting_depth, 0), COALESCE(CAST(last_modified_time AS TEXT), '')
         FROM conversation_summaries
         WHERE conversation_id = ?1",
        params![session_id],
        |r| {
            let title: Option<String> = r.get(0)?;
            let workspace_uris: Option<String> = r.get(1)?;
            let parent: Option<String> = r.get(2)?;
            let depth: i64 = r.get(3)?;
            let modified: Option<String> = r.get(4)?;
            Ok(SummaryMeta {
                title: normalize_opt_str(title),
                cwd: workspace_uris.as_deref().and_then(first_workspace_path),
                parent_conversation_id: normalize_opt_str(parent),
                nesting_depth: depth,
                last_modified_time: normalize_opt_str(modified),
            })
        },
    )
    .optional()
}

fn has_conversation_parent_ref(store_root: &Path, session_id: &str) -> bool {
    let conv_db = store_root
        .join("conversations")
        .join(format!("{session_id}.db"));
    if !conv_db.is_file() {
        return false;
    }
    let Ok(conn) = open_live_sqlite(&conv_db) else {
        return false;
    };
    conn.query_row("SELECT COUNT(*) FROM parent_references", [], |r| {
        r.get::<_, i64>(0)
    })
    .is_ok_and(|c| c > 0)
}

fn normalize_opt_str(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn first_workspace_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(uris) = serde_json::from_str::<Vec<String>>(trimmed) {
        for uri in uris {
            if let Some(decoded) = decode_file_uri(&uri) {
                return Some(decoded);
            }
        }
        return None;
    }
    decode_file_uri(trimmed)
}

fn decode_file_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("file://localhost/") {
        format!("/{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };
    let decoded = percent_decode(&stripped);
    let normalized = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        decoded[1..].to_string()
    } else {
        decoded
    };
    let clean = normalized.trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_candidate(candidate: &SourceCandidate, opts: &ParseOptions) -> Result<ParseOutcome> {
    let path = &candidate.fs_path;
    let session_id = candidate
        .inner_id
        .clone()
        .or_else(|| session_id_from_transcript_path(path))
        .unwrap_or_else(|| {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            format!(
                "{}-{}",
                safe_component(name, 80),
                short_sha256(&path.to_string_lossy())
            )
        });

    let meta = store_root_from_transcript_path(path)
        .map(|store| load_session_meta(&store, &session_id))
        .unwrap_or_default();

    let meta_is_subagent = meta.parent_conversation_id.is_some() || meta.nesting_depth > 0;
    if meta_is_subagent && !opts.include_subagents {
        return Ok(ParseOutcome::Skipped { reason: "subagent" });
    }
    if !opts.include_ephemeral
        && let Some(cwd) = meta.cwd.as_deref()
        && is_ephemeral_temp_cwd(cwd)
    {
        return Ok(ParseOutcome::Skipped {
            reason: "ephemeral_cwd",
        });
    }

    let reader = open_jsonl_reader(path)?;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut turns: Vec<Turn> = Vec::new();
    let mut has_user_input = false;
    let mut has_system_message = false;

    for (idx, line_res) in reader.lines().enumerate() {
        let line_no = (idx + 1) as u64;
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let maybe_dialogue =
            trimmed.contains("\"USER_INPUT\"") || trimmed.contains("\"PLANNER_RESPONSE\"");
        if !maybe_dialogue {
            if let Ok(hdr) = serde_json::from_str::<StepHeaderOnly>(trimmed) {
                if hdr.step_type.as_deref() == Some("SYSTEM_MESSAGE") {
                    has_system_message = true;
                }
                absorb_timestamp(hdr.created_at, &mut started_at, &mut ended_at);
            }
            continue;
        }

        let Ok(step) = serde_json::from_str::<DialogueStep>(trimmed) else {
            continue;
        };
        let ts = normalize_opt_str(step.created_at);
        absorb_timestamp(ts.clone(), &mut started_at, &mut ended_at);

        match step.step_type.as_deref() {
            Some("USER_INPUT") => {
                has_user_input = true;
                let Some(raw) = step.content.as_deref() else {
                    continue;
                };
                let cleaned = clean_user_input(raw);
                push_turn_dedup(
                    &mut turns,
                    Role::User,
                    cleaned,
                    ts,
                    SourceOffset::Lines {
                        start_line: line_no,
                        end_line: line_no,
                    },
                );
            }
            Some("PLANNER_RESPONSE") => {
                let Some(raw) = step.content.as_deref() else {
                    continue;
                };
                let cleaned = strip_injected_system_blocks(raw);
                push_turn_dedup(
                    &mut turns,
                    Role::Assistant,
                    cleaned,
                    ts,
                    SourceOffset::Lines {
                        start_line: line_no,
                        end_line: line_no,
                    },
                );
            }
            Some("SYSTEM_MESSAGE") => {
                has_system_message = true;
            }
            _ => {}
        }
    }

    let is_subagent = meta_is_subagent || (!has_user_input && has_system_message);
    if is_subagent && !opts.include_subagents {
        return Ok(ParseOutcome::Skipped { reason: "subagent" });
    }
    if turns.is_empty() {
        return Ok(ParseOutcome::Skipped {
            reason: "empty_dialogue",
        });
    }

    Ok(ParseOutcome::Session(ParsedSession {
        agent: AgentKind::Antigravity,
        session_id,
        source_path: path.to_string_lossy().into_owned(),
        cwd: meta.cwd,
        started_at,
        ended_at,
        title: meta.title,
        is_subagent,
        parent_session_id: meta.parent_conversation_id,
        turns,
    }))
}

fn absorb_timestamp(
    ts: Option<String>,
    started_at: &mut Option<String>,
    ended_at: &mut Option<String>,
) {
    if let Some(t) = normalize_opt_str(ts) {
        if started_at.is_none() {
            *started_at = Some(t.clone());
        }
        *ended_at = Some(t);
    }
}

fn clean_user_input(raw: &str) -> String {
    const STRIP_BLOCKS: &[&str] = &[
        "ADDITIONAL_METADATA",
        "USER_SETTINGS_CHANGE",
        "voice_instructions",
        "CONTEXT_SUMMARY",
        "SYSTEM_MESSAGE",
    ];
    let mut cur = raw.to_string();
    for tag in STRIP_BLOCKS {
        strip_tag_block(&mut cur, tag);
    }
    cur = cur
        .replace("<USER_REQUEST>", "")
        .replace("</USER_REQUEST>", "");
    strip_injected_system_blocks(&cur)
}

fn strip_tag_block(buf: &mut String, tag: &str) {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    while let Some(start) = buf.find(&open_pat) {
        let after_name = start + open_pat.len();
        let valid_open = buf[after_name..]
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_whitespace());
        if !valid_open {
            break;
        }
        if let Some(rel_end) = buf[after_name..].find(&close_pat) {
            let remove_end = after_name + rel_end + close_pat.len();
            buf.replace_range(start..remove_end, "");
        } else {
            break;
        }
    }
}
