use super::*;
use crate::notify::test_support::TestStore;
use crate::notify::{assistant_operations, assistant_plugins, bot_profile};
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::cell::RefCell;
use std::time::{Duration, Instant};

#[derive(Default, Serialize)]
struct Counts {
    connections: usize,
    statements: usize,
    schema_statements: usize,
}

thread_local! {
    static COUNTS: RefCell<Option<Counts>> = const { RefCell::new(None) };
}

pub(super) fn observe_open(conn: &Connection) {
    let observed = COUNTS.with_borrow_mut(|counts| {
        counts.as_mut().is_some_and(|counts| {
            counts.connections += 1;
            true
        })
    });
    if observed {
        conn.trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(record_statement));
    }
}

fn record_statement(event: TraceEvent<'_>) {
    let TraceEvent::Stmt(statement, _) = event else {
        return;
    };
    COUNTS.with_borrow_mut(|counts| {
        if let Some(counts) = counts {
            counts.statements += 1;
            if ["CREATE", "ALTER", "DROP"]
                .iter()
                .any(|prefix| statement.sql().trim_start().starts_with(prefix))
            {
                counts.schema_statements += 1;
            }
        }
    });
}

pub(crate) fn measure(label: &str, rounds: usize, work: impl Fn()) -> serde_json::Value {
    COUNTS.with_borrow_mut(|counts| *counts = Some(Counts::default()));
    let start = Instant::now();
    for _ in 0..rounds {
        work();
    }
    let elapsed = start.elapsed();
    let counts = COUNTS.with_borrow_mut(Option::take).unwrap();
    json!({"case":label,"rounds":rounds,"elapsed_us":elapsed.as_micros(),"counts":counts})
}

fn enabled_plugin(store: &std::sync::Arc<Store>) -> u64 {
    let epoch = assistant_operations::epoch_in(&open(store).unwrap()).unwrap();
    assistant_plugins::execute_guarded(
        store,
        &assistant_plugins::WriteRequest {
            operation: assistant_operations::OperationKey {
                epoch,
                id: "synthetic_io_settings".into(),
            },
            expected_revision: 1,
            command: assistant_plugins::Command::ImageSettings {
                settings: assistant_plugins::ImageSettings {
                    planner_routes: vec![crate::notify::config::ModelRoute {
                        provider_id: "synthetic".into(),
                        model_id: "planner".into(),
                    }],
                    provider_id: "synthetic".into(),
                    model_id: "image".into(),
                    per_group_hourly: 1,
                },
            },
        },
        &|| true,
    )
    .unwrap();
    assistant_plugins::execute_guarded(
        store,
        &assistant_plugins::WriteRequest {
            operation: assistant_operations::OperationKey {
                epoch,
                id: "synthetic_io_enable".into(),
            },
            expected_revision: 2,
            command: assistant_plugins::Command::Toggle {
                plugin_id: assistant_plugins::IMAGE_PLUGIN.into(),
                enabled: true,
                impact_hash: None,
            },
        },
        &|| true,
    )
    .unwrap();
    assistant_plugins::image_configuration(store)
        .unwrap()
        .generation
}

#[test]
#[ignore = "local synthetic SQL and lock-contention measurements"]
fn runtime_database_io_probe() {
    let fixture = TestStore::new("knowledge-io-probe");
    let store = &fixture.1;
    let generation = enabled_plugin(store);
    let mut results = vec![
        measure("plugin_guard", 32, || {
            assert!(assistant_plugins::plugin_current(
                store,
                assistant_plugins::IMAGE_PLUGIN,
                generation
            ))
        }),
        measure("profile_readiness", 32, || {
            assert_eq!(
                bot_profile::active_schema(store).unwrap(),
                bot_profile::SCHEMA
            )
        }),
    ];
    let writer = open(store).unwrap();
    writer
        .execute_batch("BEGIN IMMEDIATE; UPDATE plugin_registry SET body=body;")
        .unwrap();
    results.push(measure("guard_during_reserved_write", 1, || {
        let _ =
            assistant_plugins::plugin_current(store, assistant_plugins::IMAGE_PLUGIN, generation);
    }));
    writer.execute_batch("ROLLBACK; BEGIN EXCLUSIVE;").unwrap();
    results.push(measure("guard_during_exclusive_write", 1, || {
        assert!(assistant_plugins::plugin_current(
            store,
            assistant_plugins::IMAGE_PLUGIN,
            generation
        ));
    }));
    writer.execute_batch("ROLLBACK;").unwrap();
    println!("{}", serde_json::to_string(&results).unwrap());
    assert!(assistant_plugins::plugin_current(
        store,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
}

#[test]
fn runtime_guard_reads_without_schema_work_and_does_not_wait_for_a_writer() {
    let fixture = TestStore::new("knowledge-runtime-read");
    let generation = enabled_plugin(&fixture.1);
    let sampled = measure("runtime_guard", 1, || {
        assert!(assistant_plugins::plugin_current(
            &fixture.1,
            assistant_plugins::IMAGE_PLUGIN,
            generation
        ))
    });
    assert_eq!(sampled["counts"]["schema_statements"], 0);
    let writer = open(&fixture.1).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE;").unwrap();
    let start = Instant::now();
    assert!(assistant_plugins::plugin_current(
        &fixture.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
    assert!(start.elapsed() < Duration::from_millis(500));
    writer.execute_batch("ROLLBACK;").unwrap();
    assert!(assistant_plugins::plugin_current(
        &fixture.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
}

#[test]
fn runtime_connections_cannot_create_or_repair_missing_storage() {
    let fixture = TestStore::new("knowledge-no-read-repair");
    let conn = read(&fixture.1).unwrap();
    assert!(conn.execute("DELETE FROM plugin_registry", []).is_err());
    assert_eq!(
        conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, u64>(0))
            .unwrap(),
        0
    );
    drop(conn);
    let path = db_path(&fixture.1);
    let saved = path.with_extension("saved");
    std::fs::rename(&path, &saved).unwrap();
    assert!(read(&fixture.1).is_err());
    assert!(open(&fixture.1).is_err());
    assert!(!path.exists());
    std::fs::rename(&saved, &path).unwrap();
    let writer = open(&fixture.1).unwrap();
    writer
        .execute_batch("DROP TABLE learned_source_windows;")
        .unwrap();
    drop(writer);
    let reader = read(&fixture.1).unwrap();
    assert!(reader
        .prepare("SELECT * FROM learned_source_windows")
        .is_err());
    drop(reader);
    assert!(open(&fixture.1)
        .unwrap()
        .prepare("SELECT * FROM learned_source_windows")
        .is_err());
}

#[test]
fn reopening_an_installation_refuses_a_missing_knowledge_database() {
    let mut fixture = TestStore::new("knowledge-missing-reopen");
    let holder = TestStore::new("knowledge-reopen-holder");
    drop(std::mem::replace(&mut fixture.1, holder.1.clone()));
    let path = fixture.0.join("data").join(DB_NAME);
    std::fs::remove_file(&path).unwrap();
    assert!(Store::open(fixture.0.join("data"), fixture.0.join("keys/master.key")).is_err());
    assert!(!path.exists());
}

#[test]
fn runtime_checks_observe_commit_and_rollback_without_cached_authority() {
    let first = TestStore::new("knowledge-current-first");
    let second = TestStore::new("knowledge-current-second");
    let generation = enabled_plugin(&first.1);
    let second_generation = enabled_plugin(&second.1);
    let before = read(&first.1).unwrap();
    let writer = open(&first.1).unwrap();
    let path = format!(
        "$.value.plugins.\"{}\".enabled",
        assistant_plugins::IMAGE_PLUGIN
    );
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    writer
        .execute(
            "UPDATE plugin_registry SET body=json_set(body,?1,0)",
            [&path],
        )
        .unwrap();
    assert!(assistant_plugins::plugin_current(
        &first.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
    writer.execute_batch("ROLLBACK;").unwrap();
    assert!(assistant_plugins::plugin_current(
        &first.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
    writer
        .execute(
            "UPDATE plugin_registry SET body=json_set(body,?1,0)",
            [&path],
        )
        .unwrap();
    assert!(!assistant_plugins::plugin_current(
        &first.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
    assert!(assistant_plugins::plugin_current(
        &second.1,
        assistant_plugins::IMAGE_PLUGIN,
        second_generation
    ));
    assert!(!before
        .query_row(
            "SELECT json_extract(body,?1) FROM plugin_registry",
            [&path],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
}

#[test]
fn committed_snapshots_remain_readable_while_the_writer_is_committing() {
    let fixture = TestStore::new("knowledge-concurrent-publication");
    let generation = enabled_plugin(&fixture.1);
    let (committed, committing) = std::sync::mpsc::sync_channel(1);
    let (release, released) = std::sync::mpsc::sync_channel(1);
    let writer_store = fixture.1.clone();
    let writer = std::thread::spawn(move || {
        let conn = open(&writer_store).unwrap();
        conn.commit_hook(Some(move || {
            committed.send(()).is_err() || released.recv_timeout(Duration::from_secs(5)).is_err()
        }))
        .unwrap();
        let path = format!(
            "$.value.plugins.\"{}\".enabled",
            assistant_plugins::IMAGE_PLUGIN
        );
        conn.execute(
            "UPDATE plugin_registry SET body=json_set(body,?1,0)",
            [&path],
        )
        .unwrap();
    });
    committing.recv_timeout(Duration::from_secs(5)).unwrap();
    let allowed = (0..16).all(|_| {
        assistant_plugins::plugin_current(&fixture.1, assistant_plugins::IMAGE_PLUGIN, generation)
    });
    release.send(()).unwrap();
    writer.join().unwrap();
    assert!(allowed);
    assert!(!assistant_plugins::plugin_current(
        &fixture.1,
        assistant_plugins::IMAGE_PLUGIN,
        generation
    ));
}
