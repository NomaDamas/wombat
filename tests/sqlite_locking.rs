use rusqlite::Connection;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use wombat::catalog::Catalog;
use wombat::mirror::render_mirror;
use wombat::model::{AgentKind, ParsedSession, Role, SourceOffset, Turn};
use wombat::parsers::open_live_sqlite;

fn sample_session(id: &str) -> ParsedSession {
    ParsedSession {
        agent: AgentKind::Codex,
        session_id: id.to_string(),
        source_path: format!("/tmp/{id}.jsonl"),
        cwd: Some("/tmp/project".to_string()),
        title: Some(format!("Session {id}")),
        started_at: Some("2026-10-15T12:00:00Z".to_string()),
        ended_at: Some("2026-10-15T12:01:00Z".to_string()),
        is_subagent: false,
        parent_session_id: None,
        turns: vec![
            Turn {
                role: Role::User,
                timestamp: Some("2026-10-15T12:00:05Z".to_string()),
                text: format!("Question for {id}"),
                source_offset: SourceOffset::Lines {
                    start_line: 1,
                    end_line: 2,
                },
            },
            Turn {
                role: Role::Assistant,
                timestamp: Some("2026-10-15T12:00:15Z".to_string()),
                text: format!("Answer for {id}"),
                source_offset: SourceOffset::Lines {
                    start_line: 3,
                    end_line: 4,
                },
            },
        ],
    }
}

fn minsync_available() -> bool {
    Command::new("minsync")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn write_codex_session(dir: &Path, id: &str) {
    let file = dir.join(format!("rollout-2026-10-15T12-00-00-{id}.jsonl"));
    let lines = [
        json!({
            "timestamp": "2026-10-15T12:00:00Z",
            "type": "session_meta",
            "payload": {"session_id": id, "cwd": "/work/proj", "thread_source": "user"}
        }),
        json!({
            "timestamp": "2026-10-15T12:00:05Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": format!("Lock contention test prompt {id}")}]
            }
        }),
        json!({
            "timestamp": "2026-10-15T12:00:10Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": format!("Lock contention test reply {id}")}]
            }
        }),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(file, format!("{body}\n")).unwrap();
}

#[test]
fn concurrent_catalog_open_on_fresh_db_must_not_fail_with_sqlite_busy() {
    for attempt in 0..20 {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("catalog.sqlite3");
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let b = Arc::clone(&barrier);
            let p = db_path.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                Catalog::open(&p).map(|_| ())
            }));
        }
        for h in handles {
            let res = h.join().unwrap();
            assert!(
                res.is_ok(),
                "attempt {attempt}: concurrent Catalog::open failed: {:?}",
                res.err()
            );
        }
    }
}

#[test]
fn catalog_open_readonly_skips_missing_db_and_reads_under_active_wal_writer() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("catalog.sqlite3");

    assert!(Catalog::open_readonly(&db_path).unwrap().is_none());
    assert!(!db_path.exists());

    let mut catalog = Catalog::open(&db_path).unwrap();
    let session = sample_session("ro-sess-1");
    let rendered = render_mirror(&session);
    catalog
        .upsert_session(
            "codex/ro/ro-sess-1.jsonl",
            &session,
            &rendered.relative_path,
            &rendered.sha256_hex,
            &rendered.turn_spans,
        )
        .unwrap();
    drop(catalog);

    let locked = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let locked_bg = Arc::clone(&locked);
    let release_bg = Arc::clone(&release);
    let bg_path = db_path.clone();

    let writer = thread::spawn(move || {
        let conn = Connection::open(&bg_path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        locked_bg.wait();
        release_bg.wait();
        conn.execute_batch("ROLLBACK;").unwrap();
    });

    locked.wait();
    let ro = Catalog::open_readonly(&db_path).unwrap().unwrap();
    let counts = ro.count_sessions_and_turns().unwrap();
    release.wait();
    writer.join().unwrap();

    assert_eq!(counts, (1, 2));
}

#[test]
fn concurrent_catalog_writers_and_readers_succeed() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("catalog.sqlite3");
    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();

    for worker in 0..2 {
        let b = Arc::clone(&barrier);
        let p = db_path.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            let mut catalog = Catalog::open(&p)?;
            for i in 0..8 {
                let id = format!("w{worker}-s{i}");
                let session = sample_session(&id);
                let rendered = render_mirror(&session);
                catalog.upsert_session(
                    &format!("codex/{id}.jsonl"),
                    &session,
                    &rendered.relative_path,
                    &rendered.sha256_hex,
                    &rendered.turn_spans,
                )?;
            }
            Ok::<(), anyhow::Error>(())
        }));
    }

    for _ in 0..2 {
        let b = Arc::clone(&barrier);
        let p = db_path.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            for _ in 0..15 {
                if let Some(catalog) = Catalog::open_readonly(&p)? {
                    let _ = catalog.count_sessions_and_turns()?;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Ok::<(), anyhow::Error>(())
        }));
    }

    for h in handles {
        let res = h.join().unwrap();
        assert!(res.is_ok(), "concurrent worker failed: {:?}", res.err());
    }

    let ro = Catalog::open_readonly(&db_path).unwrap().unwrap();
    assert_eq!(ro.count_sessions_and_turns().unwrap(), (16, 32));
}

#[test]
fn open_live_sqlite_reads_locked_non_wal_database_via_snapshot() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("third-party.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT);
             INSERT INTO items VALUES (1, 'alpha');",
        )
        .unwrap();
    }

    let locked = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let locked_bg = Arc::clone(&locked);
    let release_bg = Arc::clone(&release);
    let bg_path = db_path.clone();

    let holder = thread::spawn(move || {
        let conn = Connection::open(&bg_path).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE; INSERT INTO items VALUES (2, 'uncommitted');")
            .unwrap();
        locked_bg.wait();
        release_bg.wait();
        conn.execute_batch("ROLLBACK;").unwrap();
    });

    locked.wait();
    let db = open_live_sqlite(&db_path).unwrap();
    let label: String = db
        .query_row("SELECT label FROM items WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    release.wait();
    holder.join().unwrap();

    assert_eq!(label, "alpha");
}

#[test]
fn concurrent_cli_sync_doctor_and_sessions_never_fail_with_database_is_locked() {
    if !minsync_available() {
        return;
    }

    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("wombat-data");
    let codex_dir = dir.path().join("codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    for idx in 0..3 {
        write_codex_session(&codex_dir, &format!("lock-e2e-{idx}"));
    }

    let bin = env!("CARGO_BIN_EXE_wombat");
    let source_arg = format!("codex={}", codex_dir.display());
    let total = 8;
    let barrier = Arc::new(Barrier::new(total));
    let mut handles = Vec::new();

    for idx in 0..total {
        let b = Arc::clone(&barrier);
        let d = data_dir.clone();
        let src = source_arg.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            let mut cmd = Command::new(bin);
            cmd.arg("--data-dir").arg(&d).arg("--source").arg(&src);
            match idx % 3 {
                0 => {
                    cmd.args(["sync", "--json"]);
                }
                1 => {
                    cmd.args(["doctor", "--json"]);
                }
                _ => {
                    cmd.args(["sessions", "--json"]);
                }
            }
            let output = cmd.output().unwrap();
            (
                idx,
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
            )
        }));
    }

    for h in handles {
        let (idx, ok, stdout, stderr) = h.join().unwrap();
        assert!(
            ok,
            "concurrent wombat command #{idx} failed:\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert!(
            !stderr.contains("database is locked"),
            "command #{idx} emitted lock error: {stderr}"
        );
    }

    let verify = Command::new(bin)
        .arg("--data-dir")
        .arg(&data_dir)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(verify.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(parsed["freshness"]["indexed_sessions"], 3);
}
