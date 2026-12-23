use crate::model::{AgentKind, ParsedSession, Role, SourceCandidate, SourceOffset, Turn};
use crate::parsers::{
    ParseOptions, ParseOutcome, build_file_item_key, file_version_token, open_jsonl_reader,
    push_turn_dedup, strip_injected_system_blocks,
};
use anyhow::Result;
use serde_json::Value;
use std::io::BufRead;
use std::path::Path;

pub fn discover(root: &Path, opts: &ParseOptions) -> Result<Vec<SourceCandidate>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    if root.is_file() {
        push_jsonl_candidate(&mut out, root);
        return Ok(out);
    }

    let chat_sessions = root.join("chat-sessions");
    if chat_sessions.is_dir() {
        collect_dir_jsonl(&mut out, &chat_sessions);
        collect_dir_jsonl(&mut out, root);
        return Ok(out);
    }

    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(out);
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_file() {
            push_jsonl_candidate(&mut out, &path);
        } else if ft.is_dir() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !opts.include_ephemeral && is_encoded_ephemeral_dir(&name_str) {
                continue;
            }
            collect_dir_jsonl(&mut out, &path);
        }
    }
    Ok(out)
}

pub fn parse_file(path: &Path, opts: &ParseOptions) -> Result<ParseOutcome> {
    let reader = open_jsonl_reader(path)?;
    let mut session_id: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut title: Option<String> = None;
    let mut is_faux_provider = false;
    let mut turns: Vec<Turn> = Vec::new();
    let mut pending_user_requests: usize = 0;

    for (idx, line_res) in reader.lines().enumerate() {
        let line_no = (idx + 1) as u64;
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if let Some(t) = &ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }

        let record_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        match record_type {
            "session" => {
                if let Some(id) = v.get("id").and_then(Value::as_str) {
                    session_id = Some(id.to_string());
                }
                if let Some(c) = v.get("cwd").and_then(Value::as_str) {
                    cwd = Some(c.to_string());
                }
                if let Some(t) = v.get("timestamp").and_then(Value::as_str) {
                    started_at = Some(t.to_string());
                }
                if title.is_none()
                    && let Some(t) = v.get("title").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    title = Some(t.trim().to_string());
                }
            }
            "title" | "title_change" => {
                if let Some(t) = v.get("title").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    title = Some(t.trim().to_string());
                }
            }
            "model_change" => {
                if v.get("provider").and_then(Value::as_str) == Some("faux") {
                    is_faux_provider = true;
                }
            }
            "custom" => {
                if v.get("customType").and_then(Value::as_str) == Some("autorag.user-request")
                    && let Some(raw_text) = v
                        .get("data")
                        .and_then(|d| d.get("text"))
                        .and_then(Value::as_str)
                {
                    let cleaned = strip_injected_system_blocks(raw_text);
                    if !cleaned.is_empty() {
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
                        pending_user_requests += 1;
                    }
                }
            }
            "message" => {
                let Some(msg) = v.get("message") else {
                    continue;
                };
                let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("");
                match role_str {
                    "user" => {
                        if msg.get("attribution").and_then(Value::as_str) == Some("agent") {
                            continue;
                        }
                        if pending_user_requests > 0 {
                            pending_user_requests -= 1;
                            continue;
                        }
                        let raw = extract_content_text(msg.get("content"));
                        if let Some(cleaned) = unwrap_autorag_user_prompt(&raw) {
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
                    }
                    "assistant" => {
                        pending_user_requests = 0;
                        let stop_reason = msg.get("stopReason").and_then(Value::as_str);
                        if matches!(stop_reason, Some("toolUse" | "aborted" | "error")) {
                            continue;
                        }
                        let text = extract_content_text(msg.get("content"));
                        push_turn_dedup(
                            &mut turns,
                            Role::Assistant,
                            text,
                            ts,
                            SourceOffset::Lines {
                                start_line: line_no,
                                end_line: line_no,
                            },
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if !opts.include_ephemeral {
        if is_faux_provider {
            return Ok(ParseOutcome::Skipped {
                reason: "faux_automation",
            });
        }
        if let Some(c) = cwd.as_deref()
            && is_dazzi_ephemeral_cwd(c)
        {
            return Ok(ParseOutcome::Skipped {
                reason: "ephemeral_cwd",
            });
        }
    }

    if turns.is_empty() {
        return Ok(ParseOutcome::Skipped {
            reason: "empty_dialogue",
        });
    }

    if title.is_none() {
        title = resolve_dazzi_chat_title(path);
    }

    let resolved_id = session_id.unwrap_or_else(|| derive_session_id(path));
    Ok(ParseOutcome::Session(ParsedSession {
        agent: AgentKind::Dazzi,
        session_id: resolved_id,
        source_path: path.to_string_lossy().into_owned(),
        cwd,
        started_at,
        ended_at,
        title,
        is_subagent: false,
        parent_session_id: None,
        turns,
    }))
}

fn collect_dir_jsonl(out: &mut Vec<SourceCandidate>, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            push_jsonl_candidate(out, &entry.path());
        }
    }
}

fn push_jsonl_candidate(out: &mut Vec<SourceCandidate>, path: &Path) {
    if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
        return;
    }
    let Ok(version) = file_version_token(path) else {
        return;
    };
    out.push(SourceCandidate {
        agent: AgentKind::Dazzi,
        item_key: build_file_item_key(AgentKind::Dazzi, path),
        version,
        source_path: path.to_string_lossy().into_owned(),
        fs_path: path.to_path_buf(),
        inner_id: None,
    });
}

fn extract_content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return strip_injected_system_blocks(s);
    }
    let Some(arr) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in arr {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        if let Some(raw) = block.get("text").and_then(Value::as_str) {
            let cleaned = strip_injected_system_blocks(raw);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
    }
    parts.join("\n\n")
}

fn unwrap_autorag_user_prompt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_internal_continuation_prompt(trimmed) {
        return None;
    }

    const DIRECT_PREFIXES: &[&str] = &[
        "Answer this original query immediately:",
        "Query:",
        "Answer this query directly from your own knowledge:",
        "Handle this request now, in this one turn:",
    ];
    for prefix in DIRECT_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let first_block = rest.trim_start().split("\n\n").next().unwrap_or("").trim();
            return (!first_block.is_empty()).then(|| first_block.to_string());
        }
    }

    if trimmed.starts_with("Goal: handle this request completely")
        && let Some((_, rest)) = trimmed.split_once(':')
        && let Some((_, query_part)) = rest.split_once(':')
    {
        let first_block = query_part
            .trim_start()
            .split("\n\n")
            .next()
            .unwrap_or("")
            .trim();
        if !first_block.is_empty() {
            return Some(first_block.to_string());
        }
    }

    Some(trimmed.to_string())
}

fn is_internal_continuation_prompt(text: &str) -> bool {
    const INTERNAL_PREFIXES: &[&str] = &[
        "Original query:",
        "The user has ALREADY received",
        "The user sent a correction",
        "Continue working on the original request",
    ];
    INTERNAL_PREFIXES.iter().any(|p| text.starts_with(p))
}

fn is_dazzi_ephemeral_cwd(cwd: &str) -> bool {
    let normalized = cwd.trim().replace('\\', "/");
    let p = normalized.trim_end_matches('/').to_ascii_lowercase();
    p == "/tmp"
        || p == "/private/tmp"
        || p.starts_with("/tmp/")
        || p.starts_with("/private/tmp/")
        || p.starts_with("/var/folders/")
        || p.starts_with("/private/var/folders/")
        || p.contains("/appdata/local/temp")
        || p.contains("/.bench/ws-")
        || p.contains("/.bench-ws-")
}

fn is_encoded_ephemeral_dir(dir_name: &str) -> bool {
    dir_name.starts_with("--tmp-")
        || dir_name == "--tmp--"
        || dir_name.starts_with("--private-tmp-")
        || dir_name.starts_with("--var-folders-")
        || dir_name.starts_with("--private-var-folders-")
}

fn resolve_dazzi_chat_title(session_path: &Path) -> Option<String> {
    let sessions_dir = session_path.parent()?;
    let filename = session_path.file_name()?.to_str()?;
    let index_raw = std::fs::read_to_string(sessions_dir.join("index.json")).ok()?;
    let index_val: Value = serde_json::from_str(&index_raw).ok()?;
    let chats_map = index_val.get("chats")?.as_object()?;
    let chat_id = chats_map.iter().find_map(|(cid, mapped)| {
        let mapped_str = mapped.as_str()?;
        let mapped_name = Path::new(mapped_str).file_name().and_then(|s| s.to_str());
        if mapped_str == filename || mapped_name == Some(filename) {
            Some(cid.as_str())
        } else {
            None
        }
    })?;

    let app_dir = sessions_dir.parent()?;
    let history_raw =
        std::fs::read_to_string(app_dir.join("chat-history").join("chats.json")).ok()?;
    let history_val: Value = serde_json::from_str(&history_raw).ok()?;
    let entries = history_val
        .as_array()
        .or_else(|| history_val.get("chats").and_then(Value::as_array))?;
    entries.iter().find_map(|entry| {
        if entry.get("id").and_then(Value::as_str) != Some(chat_id) {
            return None;
        }
        entry
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToString::to_string)
    })
}

fn derive_session_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dazzi-session");
    if let Some((_, uuid)) = stem.rsplit_once('_')
        && uuid.len() >= 8
    {
        return uuid.to_string();
    }
    stem.to_string()
}
