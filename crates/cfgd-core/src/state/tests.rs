use crate::errors::CfgdError;
use rusqlite::params;

use super::*;

/// Every column an `ALTER TABLE … ADD COLUMN` migration introduces, keyed by
/// that migration's index in [`MIGRATIONS`].
///
/// SQLite has no idempotent `ADD COLUMN`: replaying one raises
/// `duplicate column name`, which aborts and rolls back the whole migration
/// batch. So a fixture reproducing an older database has to reproduce its
/// SCHEMA too, not just its `schema_version` row.
///
/// The index is the runner's own key — it replays every migration whose index
/// is at or above the recorded version — so a column is dropped under exactly
/// the condition its migration will run again.
const ADDED_COLUMNS: &[(usize, &str, &str)] = &[
    (2, "apply_journal", "script_output"),
    (4, "managed_resources", "uninstall_cmd"),
    (6, "drift_events", "resolved_at"),
    (7, "file_backups", "existed"),
    (14, "apply_journal", "completion_index"),
    (16, "backup_runs", "kind"),
    (17, "pending_decisions", "content_hash"),
    (18, "config_sources", "last_commit_signed"),
    (19, "managed_resources", "file_hashes"),
    (29, "managed_resources", "kind"),
    (29, "managed_resources", "manager"),
    (34, "file_backups", "owner"),
    (34, "pruned_backups", "owner"),
    (42, "managed_resources", "module"),
    (44, "written_files", "undeclared"),
    (45, "written_files", "needs_one_of"),
];

/// Every `ADD COLUMN` migration must be listed in [`ADDED_COLUMNS`].
///
/// The list is what lets a fixture present an older database, and a migration
/// missing from it does not fail its own test — it fails every OTHER rewind
/// test, replaying its `ADD COLUMN` onto a column that is already there. The
/// walk reads the real migration array, so the next one added is checked
/// without anyone remembering this list exists.
#[test]
fn every_add_column_migration_is_registered_for_rewinding() {
    let unregistered: Vec<usize> = MIGRATIONS
        .iter()
        .enumerate()
        .filter(|(_, sql)| sql.to_uppercase().contains("ADD COLUMN"))
        .filter(|(i, _)| !ADDED_COLUMNS.iter().any(|(at, _, _)| at == i))
        .map(|(i, _)| i)
        .collect();
    assert!(
        unregistered.is_empty(),
        "migrations {unregistered:?} add a column that no ADDED_COLUMNS row un-adds, \
         so every rewind fixture will replay it onto a column that already exists"
    );
}

/// Present `store` as the database it was at `version`, so reopening replays
/// every migration from `version` on exactly as a real upgrade would.
///
/// Winding the version row back alone is not enough — see [`ADDED_COLUMNS`].
fn rewind_schema_version(store: &StateStore, version: usize) {
    for (added_at, table, column) in ADDED_COLUMNS {
        if *added_at >= version {
            store
                .conn
                .execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                .unwrap_or_else(|e| panic!("cannot un-add {table}.{column}: {e}"));
        }
    }
    store
        .conn
        .execute(
            "UPDATE schema_version SET version = ?1",
            params![version as i64],
        )
        .unwrap();
}

#[test]
fn open_in_memory() {
    let store = StateStore::open_in_memory().unwrap();
    assert!(store.last_apply().unwrap().is_none());
}

#[test]
fn record_and_retrieve_apply() {
    let store = StateStore::open_in_memory().unwrap();
    let id = store
        .record_apply(
            "default",
            "abc123",
            ApplyStatus::Success,
            Some("{\"files\": 3}"),
        )
        .unwrap();
    assert!(id > 0);

    let last = store.last_apply().unwrap().unwrap();
    assert_eq!(last.id, id);
    assert_eq!(last.profile, "default");
    assert_eq!(last.plan_hash, "abc123");
    assert_eq!(last.status, ApplyStatus::Success);
    assert_eq!(last.summary.as_deref(), Some("{\"files\": 3}"));
}

#[test]
fn history_returns_most_recent_first() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_apply("p1", "h1", ApplyStatus::Success, None)
        .unwrap();
    store
        .record_apply("p2", "h2", ApplyStatus::Partial, None)
        .unwrap();
    store
        .record_apply("p3", "h3", ApplyStatus::Failed, None)
        .unwrap();

    let history = store.history(10).unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].profile, "p3");
    assert_eq!(history[1].profile, "p2");
    assert_eq!(history[2].profile, "p1");
}

#[test]
fn history_respects_limit() {
    let store = StateStore::open_in_memory().unwrap();
    for i in 0..10 {
        store
            .record_apply(&format!("p{}", i), "h", ApplyStatus::Success, None)
            .unwrap();
    }

    let history = store.history(3).unwrap();
    assert_eq!(history.len(), 3);
}

#[test]
fn record_and_retrieve_drift() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift(
            "file",
            "/home/user/.zshrc",
            Some("abc"),
            Some("def"),
            "local",
        )
        .unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].resource_type, "file");
    assert_eq!(events[0].resource_id, "/home/user/.zshrc");
    assert_eq!(events[0].expected.as_deref(), Some("abc"));
    assert_eq!(events[0].actual.as_deref(), Some("def"));
    assert!(events[0].resolved_by.is_none());
}

#[test]
fn last_scan_at_is_none_before_the_first_scan() {
    let store = StateStore::open_in_memory().unwrap();
    assert_eq!(store.last_scan_at().unwrap(), None);
}

#[test]
fn record_scan_upserts_the_single_row() {
    let store = StateStore::open_in_memory().unwrap();
    // Seeded with a value no clock will ever produce, so the assertions below
    // turn on whether the UPSERT replaced it — two back-to-back
    // `record_scan()` calls could not: `utc_now_iso8601` is second-resolution,
    // so they usually stamp the same string and every comparison between them
    // holds whether or not the second write landed at all.
    store
        .conn
        .execute(
            "INSERT INTO last_scan (id, timestamp) VALUES (1, '2000-01-01T00:00:00Z')",
            [],
        )
        .unwrap();

    let stamped = store
        .record_scan()
        .expect("the upsert must report its stamp");
    assert_ne!(stamped, "2000-01-01T00:00:00Z");
    assert_eq!(
        store.last_scan_at().unwrap().as_deref(),
        Some(stamped.as_str()),
        "the scan did not replace the row already holding id = 1"
    );

    let rows: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM last_scan", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1, "last_scan holds exactly one machine-wide row");
}

#[test]
fn freezing_the_scan_stamp_refuses_the_write_and_keeps_the_row_readable() {
    let store = StateStore::open_in_memory().unwrap();
    crate::test_helpers::freeze_last_scan_at(&store, "2000-01-01T00:00:00Z").unwrap();

    assert_eq!(store.record_scan(), None, "a frozen row accepted a write");
    assert_eq!(
        store.last_scan_at().unwrap().as_deref(),
        Some("2000-01-01T00:00:00Z"),
        "the read a caller makes before it scans must still answer"
    );
}

/// A seam a fixture may reach twice — a store frozen during setup and
/// re-pinned by the body — must not fail the second call, and must answer
/// with the stamp the second call named.
#[test]
fn refreezing_the_scan_stamp_repins_it_rather_than_failing() {
    let store = StateStore::open_in_memory().unwrap();
    crate::test_helpers::freeze_last_scan_at(&store, "2000-01-01T00:00:00Z").unwrap();
    crate::test_helpers::freeze_last_scan_at(&store, "2001-02-03T04:05:06Z").unwrap();

    assert_eq!(
        store.last_scan_at().unwrap().as_deref(),
        Some("2001-02-03T04:05:06Z"),
        "the second freeze must own the pinned stamp"
    );
    assert_eq!(
        store.record_scan(),
        None,
        "re-freezing must leave the refusal in place"
    );
}

#[test]
fn record_scan_reports_no_stamp_when_the_write_is_refused() {
    let store = StateStore::open_in_memory().unwrap();
    // Removing the table is the one refusal reachable without a second
    // process holding the file, and it drives the same swallowed-error arm a
    // locked or corrupt store would: the run must not fail, and the caller
    // must be told the stamp it would have rendered was never persisted.
    store.conn.execute("DROP TABLE last_scan", []).unwrap();

    assert_eq!(
        store.record_scan(),
        None,
        "a refused write reported a timestamp no row holds"
    );
}

#[test]
fn resolve_drift_links_to_apply() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/test", Some("a"), Some("b"), "local")
        .unwrap();

    let apply_id = store
        .record_apply("default", "h", ApplyStatus::Success, None)
        .unwrap();
    store.resolve_drift(apply_id, "file", "/test").unwrap();

    let events = store.unresolved_drift().unwrap();
    assert!(events.is_empty());
}

#[test]
fn record_drift_upserts_same_resource() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/etc/hosts", None, Some("drift detected"), "local")
        .unwrap();
    store
        .record_drift("file", "/etc/hosts", None, Some("drift detected"), "local")
        .unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(
        events.len(),
        1,
        "recording the same resource twice must yield ONE unresolved row, not two"
    );
    assert_eq!(events[0].resource_type, "file");
    assert_eq!(events[0].resource_id, "/etc/hosts");
}

/// A re-affirming producer that knows less than the one before it leaves the
/// stored operands alone.
///
/// The CLI live check words a missing package `installed` / `not installed`;
/// the daemon tick re-affirms the SAME row off its plan and knows only that
/// the package is planned, so it passes `None` for both. Blanking the pair
/// there erased the words `status` renders, and the row then read as a version
/// mismatch on a package that was simply absent. `Some` still re-words a
/// stored operand — only `None` is a non-statement.
#[test]
fn record_drift_keeps_stored_operands_a_reaffirming_producer_does_not_restate() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift(
            "package",
            "brew:jq",
            Some("installed"),
            Some("not installed"),
            "local",
        )
        .unwrap();
    store
        .record_drift("package", "brew:jq", None, None, "daemon")
        .unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 1, "the re-affirmation upserts the one row");
    assert_eq!(
        (events[0].expected.as_deref(), events[0].actual.as_deref()),
        (Some("installed"), Some("not installed")),
        "a `None` operand leaves the stored one alone"
    );
    assert_eq!(events[0].source, "daemon", "the source still moves");

    store
        .record_drift("package", "brew:jq", Some("1.7"), Some("1.6"), "local")
        .unwrap();
    let events = store.unresolved_drift().unwrap();
    assert_eq!(
        (events[0].expected.as_deref(), events[0].actual.as_deref()),
        (Some("1.7"), Some("1.6")),
        "a `Some` operand still re-words the stored one"
    );
}

#[test]
fn record_drift_distinct_resources_stay_separate() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/etc/hosts", None, Some("x"), "local")
        .unwrap();
    store
        .record_drift("file", "/etc/resolv.conf", None, Some("x"), "local")
        .unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 2, "distinct resources keep distinct rows");
}

#[test]
fn resolve_drift_not_in_resolves_complement() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/keep", None, Some("x"), "local")
        .unwrap();
    store
        .record_drift("file", "/heal", None, Some("x"), "local")
        .unwrap();

    // Only /keep is still drifting this tick; /heal healed.
    let current = vec![("file".to_string(), "/keep".to_string())];
    store.resolve_drift_not_in(&current).unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 1, "the healed row must be resolved");
    assert_eq!(events[0].resource_id, "/keep");
}

#[test]
fn resolve_drift_not_in_matches_on_full_tuple_not_id_alone() {
    // Two rows share resource_id "/etc/x" but differ by resource_type. Keeping
    // only the (file, /etc/x) pair must resolve the (secret, /etc/x) row — the
    // composite-key match must not treat the shared id as "still drifting".
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/etc/x", None, Some("x"), "local")
        .unwrap();
    store
        .record_drift("secret", "/etc/x", None, Some("x"), "local")
        .unwrap();

    let current = vec![("file".to_string(), "/etc/x".to_string())];
    store.resolve_drift_not_in(&current).unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 1, "only the matching tuple survives");
    assert_eq!(events[0].resource_type, "file");
    assert_eq!(events[0].resource_id, "/etc/x");
}

/// A key set past the staging chunk is still ONE call and ONE answer, in both
/// membership directions and inside the caller's transaction, as the daemon
/// tick calls it.
///
/// The size is past SQLite's 32766-parameter ceiling on purpose — two
/// parameters per key — because that is the failure the staging table exists
/// to remove: a set this big bound into one inline `VALUES` list errors the
/// whole tick out. The complement half is what a per-chunk `NOT IN` would get
/// wrong, so both directions are driven.
#[test]
fn a_key_set_past_the_chunk_resolves_in_one_call_under_one_transaction() {
    const KEYS: usize = 20_000;
    let keys: Vec<(String, String)> = (0..KEYS)
        .map(|n| ("file".to_string(), format!("/etc/f{n}")))
        .collect();

    let store = StateStore::open_in_memory().unwrap();
    store
        .in_transaction(|| {
            for (rtype, rid) in &keys {
                store.record_drift(rtype, rid, None, Some("x"), "local")?;
            }
            store.record_drift("file", "/etc/outsider", None, Some("x"), "local")
        })
        .unwrap();
    assert_eq!(store.unresolved_drift().unwrap().len(), KEYS + 1);

    store
        .in_transaction(|| store.resolve_drift_in(&keys))
        .unwrap();
    let left = store.unresolved_drift().unwrap();
    assert_eq!(left.len(), 1, "every named key resolved in the one call");
    assert_eq!(left[0].resource_id, "/etc/outsider");

    // The complement direction: a chunked staging table must still answer as
    // ONE set, never once per chunk — a per-chunk `NOT IN` resolves every row
    // the other chunks name.
    let store = StateStore::open_in_memory().unwrap();
    store
        .in_transaction(|| {
            for (rtype, rid) in &keys {
                store.record_drift(rtype, rid, None, Some("x"), "local")?;
            }
            Ok::<_, CfgdError>(())
        })
        .unwrap();
    let still_drifting = &keys[..KEYS - 1];
    store
        .in_transaction(|| store.resolve_drift_not_in(still_drifting))
        .unwrap();
    let left = store.unresolved_drift().unwrap();
    assert_eq!(
        left.len(),
        KEYS - 1,
        "only the row outside the set resolved"
    );
}

#[test]
fn resolve_drift_in_resolves_only_the_named_keys() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift(
            "module",
            "nvim/.config/nvim/init.lua",
            None,
            Some("x"),
            "local",
        )
        .unwrap();
    store
        .record_drift("module", "other/.zshrc", None, Some("x"), "local")
        .unwrap();
    store
        .record_drift("file", "/etc/hosts", None, Some("x"), "local")
        .unwrap();

    // A module-scoped scan re-checked nvim's file and found it clean; it can
    // vouch for nothing else, so only the named key resolves.
    let healed = vec![(
        "module".to_string(),
        "nvim/.config/nvim/init.lua".to_string(),
    )];
    store.resolve_drift_in(&healed).unwrap();

    let events = store.unresolved_drift().unwrap();
    assert_eq!(events.len(), 2, "only the named key resolves");
    assert!(
        events
            .iter()
            .all(|e| e.resource_id != "nvim/.config/nvim/init.lua"),
        "the healed row must be resolved"
    );
}

#[test]
fn resolve_drift_in_with_no_keys_resolves_nothing() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/a", None, Some("x"), "local")
        .unwrap();

    // The scoped counterpart of `resolve_drift_not_in` inverts the empty-set
    // meaning: a scan that verified nothing clean proves nothing healed.
    store.resolve_drift_in(&[]).unwrap();

    assert_eq!(
        store.unresolved_drift().unwrap().len(),
        1,
        "an empty healed set must resolve nothing"
    );
}

#[test]
fn resolve_all_drift_clears_everything() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/a", None, Some("x"), "local")
        .unwrap();
    store
        .record_drift("file", "/b", None, Some("x"), "local")
        .unwrap();

    store.resolve_all_drift().unwrap();

    assert!(
        store.unresolved_drift().unwrap().is_empty(),
        "resolve_all_drift must clear every unresolved row"
    );
}

#[test]
fn snapshot_reset_resolves_healed_resource() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "/x", None, Some("drift detected"), "local")
        .unwrap();
    assert_eq!(store.unresolved_drift().unwrap().len(), 1);

    // Next reconcile tick: X no longer drifts (current set is empty).
    let current: Vec<(String, String)> = Vec::new();
    store.resolve_drift_not_in(&current).unwrap();

    assert!(
        store.unresolved_drift().unwrap().is_empty(),
        "a clean reconcile snapshot must drive the unresolved count back to 0"
    );
}

#[test]
fn upsert_managed_resource() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource(
            "file",
            "/home/.zshrc",
            "file",
            None,
            "local",
            Some("hash1"),
            None,
        )
        .unwrap();

    let resources = store.managed_resources().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].resource_type, "file");
    assert_eq!(resources[0].resource_id, "/home/.zshrc");
    assert_eq!(resources[0].last_hash.as_deref(), Some("hash1"));

    // Update with new hash
    store
        .upsert_managed_resource(
            "file",
            "/home/.zshrc",
            "file",
            None,
            "local",
            Some("hash2"),
            None,
        )
        .unwrap();

    let resources = store.managed_resources().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].last_hash.as_deref(), Some("hash2"));
}

/// A command can write before it opens the store as well as after, and a store
/// that cannot take the record leaves it for one that can.
#[test]
fn a_store_records_what_its_command_wrote_around_opening_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let (before, after) = (dir.path().join("before"), dir.path().join("after"));
    let hash_of = |path: &Path| {
        let store = StateStore::open(&db).unwrap();
        store.written_file(path).unwrap().and_then(|file| file.hash)
    };
    drop(StateStore::open(&db).unwrap());

    crate::write_recorded(&before, "one").unwrap();
    drop(StateStore::open_in_memory().unwrap());
    drop(StateStore::open_read_only(&db).unwrap());
    let store = StateStore::open(&db).unwrap();
    crate::write_recorded(&after, "two").unwrap();
    assert_eq!(store.written_file(&before).unwrap(), None);
    drop(store);

    assert_eq!(hash_of(&before), Some(crate::sha256_hex(b"one")));
    assert_eq!(hash_of(&after), Some(crate::sha256_hex(b"two")));

    // The deploy came last, so its hash is the one that stays.
    let store = StateStore::open(&db).unwrap();
    crate::write_recorded(&after, "three").unwrap();
    store
        .record_written_file(&after, Some("deployed"), Some(false))
        .unwrap();
    drop(store);
    assert_eq!(hash_of(&after).as_deref(), Some("deployed"));

    // One others could read keeps no hash, as for a restored file.
    let mut shared = StateStore::open(&db).unwrap();
    shared.owner_only = false;
    crate::write_recorded(&before, "four").unwrap();
    drop(shared);
    assert_eq!(hash_of(&before), None);
}

/// What a command writes over a hand edit is as much the edit's only copy as the
/// edit was, whichever later version of the document a snapshot is taken of.
#[test]
fn a_rewritten_document_names_the_versions_that_have_the_edit_in_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let file = dir.path().join("cfgd.yaml");
    let hash = |text: &str| crate::sha256_hex(text.as_bytes());
    let write = |versions: &[&str]| {
        for text in versions {
            crate::write_recorded(&file, text).unwrap();
        }
        let store = StateStore::open(&db).unwrap();
        drop(store);
        let store = StateStore::open(&db).unwrap();
        store.written_file(&file).unwrap().unwrap().needs_one_of
    };
    let named = |versions: &[&str]| Some(versions.iter().map(|text| hash(text)).collect());

    assert_eq!(write(&["new"]), named(&["new"]), "nothing was there");
    assert_eq!(write(&["one"]), named(&["new", "one"]));
    std::fs::write(&file, "edited").unwrap();
    assert_eq!(write(&["two", "three"]), named(&["edited", "three"]));
    assert_eq!(write(&["four"]), named(&["edited", "three", "four"]));
    assert_eq!(write(&["four"]), named(&["edited", "three", "four"]));

    // An edit between two writes of one run is an edit all the same.
    crate::write_recorded(&file, "five").unwrap();
    std::fs::write(&file, "edited again").unwrap();
    assert_eq!(write(&["six"]), named(&["edited again", "six"]));

    // What the config deployed can be deployed again, and what a command made of
    // it cannot.
    let store = StateStore::open(&db).unwrap();
    store
        .record_written_file(&file, Some(&hash("six")), Some(false))
        .unwrap();
    drop(store);
    assert_eq!(write(&["six"]), None);
    assert_eq!(write(&["seven"]), named(&["six", "seven"]));
    assert_eq!(write(&["eight"]), named(&["six", "seven", "eight"]));

    std::fs::write(&file, "edited last").unwrap();
    let many: Vec<String> = (0..40).map(|n| n.to_string()).collect();
    for text in &many {
        write(&[text]);
    }
    let kept = write(&["last"]).unwrap();
    assert_eq!(kept.len(), 32);
    assert_eq!(kept.last(), Some(&hash("last")));

    // Without a hash on record, nothing says which snapshot would do.
    let mut shared = StateStore::open(&db).unwrap();
    shared.owner_only = false;
    shared.record_undeclared_file(&file, None, "any").unwrap();
    let written = shared.written_file(&file).unwrap().unwrap();
    assert_eq!((written.hash, written.needs_one_of), (None, Some(vec![])));
}

/// Part of the file is somebody else's, and a snapshot of any version since they
/// last changed it has that part.
#[test]
fn a_file_cfgd_edits_names_the_versions_that_have_the_users_part_in_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StateStore::open(&dir.path().join("state.db")).unwrap();
    let file = &dir.path().join(".profile");
    let edit = |store: &StateStore, before: &str, hash: &str| {
        store
            .record_edited_file(file, before, hash, Some(false))
            .unwrap();
        assert!(
            store.kept_files().unwrap().is_empty(),
            "a config declares it"
        );
        let written = store.written_file(file).unwrap().unwrap();
        assert_eq!(written.hash.as_deref(), Some(hash));
        written.needs_one_of.unwrap().join(" ")
    };

    assert_eq!(edit(&store, "users", "one"), "users one");
    assert_eq!(edit(&store, "one", "one"), "users one", "found as it was");
    assert_eq!(edit(&store, "one", "two"), "users one two");
    assert_eq!(edit(&store, "edited", "three"), "edited three");
    assert_eq!(edit(&store, "edited", "edited"), "edited", "left as edited");

    store
        .record_written_file(file, Some("copy"), Some(false))
        .unwrap();
    store
        .record_edited_file(file, "copy", "line added", None)
        .unwrap();
    let written = store.written_file(file).unwrap().unwrap();
    assert_eq!(written.needs_one_of, None, "the config has all of it");
    store.record_undeclared_file(file, None, "back").unwrap();
    assert_eq!(edit(&store, "back", "five"), "back five");

    // The content before may have been a secret's, which others could guess at.
    store.owner_only = false;
    assert_eq!(edit(&store, "secret", "six"), "six");
}

#[test]
fn what_a_restore_put_back_outlives_the_record_of_the_deploy_it_replaced() {
    let store = StateStore::open_in_memory().unwrap();
    let (put_back, deployed) = (Path::new("/home/dir/a"), Path::new("/home/dir/b"));
    for path in [put_back, deployed] {
        store
            .record_written_file(path, Some("copy"), Some(true))
            .unwrap();
    }
    assert_eq!(store.kept_files().unwrap(), [""; 0]);
    store
        .record_undeclared_file(put_back, None, "users")
        .unwrap();

    store.forget_deployed_file("/home/dir").unwrap();

    assert_eq!(store.kept_files().unwrap(), ["/home/dir/a"]);
    assert_eq!(
        store.written_file(put_back).unwrap(),
        Some(WrittenRecord {
            hash: Some("users".to_string()),
            holds_secret: Some(true),
            needs_one_of: Some(vec!["users".to_string()]),
        })
    );
    assert_eq!(store.written_file(deployed).unwrap(), None);

    // A deploy over it is the config's again.
    store
        .record_written_file(put_back, Some("copy"), None)
        .unwrap();
    assert_eq!(store.kept_files().unwrap(), [""; 0]);
}

#[test]
fn the_last_write_at_a_path_is_the_one_its_record_describes() {
    let store = StateStore::open_in_memory().unwrap();
    let token = Path::new("/home/token");
    let recorded = |path: &Path| {
        (store.written_file(path).unwrap()).map(|written| (written.hash, written.holds_secret))
    };
    let hash = |text: &str| Some(text.to_string());
    assert_eq!(recorded(token), None);

    store
        .record_written_file(token, Some("first"), Some(true))
        .unwrap();
    store
        .record_written_file(token, Some("second"), None)
        .unwrap();
    assert_eq!(recorded(token), Some((hash("second"), Some(true))));

    store.forget_written_hash("/home/token").unwrap();
    assert_eq!(recorded(token), Some((None, Some(true))));

    // A secret's record is no licence to delete or replace its file.
    store
        .record_written_file(token, Some("third"), Some(true))
        .unwrap();
    assert!(
        store
            .deployed_hashes_for_path("/home/token")
            .unwrap()
            .is_empty()
    );

    // A link takes the place of a copied directory and of what was in it.
    let (dir, inside, beside) = (
        Path::new("/home/dir"),
        Path::new("/home/dir/a"),
        Path::new("/home/dir2"),
    );
    for path in [inside, beside] {
        store
            .record_written_file(path, Some("copy"), Some(false))
            .unwrap();
    }
    store.record_linked_file(dir).unwrap();
    assert_eq!(recorded(dir), Some((None, Some(false))));
    assert_eq!(recorded(inside), None);
    assert_eq!(recorded(beside), Some((hash("copy"), Some(false))));
}

#[test]
fn a_hash_is_printable_only_where_no_secret_can_be_in_the_file() {
    let store = StateStore::open_in_memory().unwrap();
    let row = |kind: &str, id: &str| {
        store
            .upsert_managed_resource(kind, id, kind, None, "local", Some("hash"), None)
            .unwrap();
    };
    for (id, holds_secret) in [("/copied", Some(false)), ("/resolved", Some(true))] {
        row("file", id);
        store
            .record_written_file(Path::new(id), Some("hash"), holds_secret)
            .unwrap();
    }
    row("file", "/earlier");
    row("secret", "/token");
    row("env", "/env");
    row("package", "brew/bat");
    let printable = |store: &StateStore| -> Vec<String> {
        (store.managed_resources().unwrap().into_iter())
            .filter(|row| row.hash_is_printable())
            .map(|row| row.resource_id)
            .collect()
    };
    assert_eq!(printable(&store), ["/copied", "brew/bat"]);

    assert_eq!(
        store.files_of_unknown_content().unwrap(),
        [("/earlier".to_string(), "hash".to_string())].into()
    );
    store.mark_free_of_secrets("/earlier", "as found").unwrap();
    assert_eq!(printable(&store), ["/copied", "/earlier", "brew/bat"]);
    // The recorded hash can be of content that had a secret in it.
    let rows = store.managed_resources().unwrap();
    let hash_of = |id: &str| {
        let row = rows.iter().find(|row| row.resource_id == id).unwrap();
        row.last_hash.clone()
    };
    assert_eq!(hash_of("/earlier").as_deref(), Some("as found"));
    assert_eq!(hash_of("/copied").as_deref(), Some("hash"));
}

#[test]
fn every_open_restricts_the_store_and_its_logs() {
    use crate::test_helpers::{let_every_user_read, only_its_owner_reads};
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("token");
    // What is made in the directory lets every user in unless cfgd says no.
    let_every_user_read(dir.path());
    let files = ["state.db", "state.db-wal", "state.db-shm"].map(|name| dir.path().join(name));
    // Held open, so its log files stand beside it for the second open.
    let held = StateStore::open_in_dir(dir.path()).unwrap();
    assert!(held.may_hold_hash_of_secret(&target));
    held.upsert_managed_resource("file", "/a", "file", None, "local", None, None)
        .unwrap();
    for file in &files {
        assert!(only_its_owner_reads(file), "{file:?}");
    }

    for file in &files {
        let_every_user_read(file);
        assert!(!only_its_owner_reads(file), "{file:?}");
    }
    let store = StateStore::open_in_dir(dir.path()).unwrap();
    for file in &files {
        assert!(only_its_owner_reads(file), "{file:?}");
    }
    assert!(store.may_hold_hash_of_secret(&target));
    assert_eq!(store.managed_resources().unwrap().len(), 1);
}

/// Another name for the database is what keeps cfgd from restricting it.
#[test]
fn the_logs_of_a_store_that_cannot_be_restricted_are_restricted_all_the_same() {
    use crate::test_helpers::{let_every_user_read, only_its_owner_reads};
    let dir = tempfile::tempdir().unwrap();
    let files = ["state.db", "state.db-wal", "state.db-shm"].map(|name| dir.path().join(name));
    // Held open, so its log files stand beside it for the second open.
    let held = StateStore::open_in_dir(dir.path()).unwrap();
    held.upsert_managed_resource("file", "/a", "file", None, "local", None, None)
        .unwrap();
    for file in &files {
        let_every_user_read(file);
    }
    std::fs::hard_link(&files[0], dir.path().join("second")).unwrap();

    let store = StateStore::open_in_dir(dir.path()).unwrap();

    assert!(!store.may_hold_hash_of_secret(&dir.path().join("token")));
    let private = files.each_ref().map(|file| only_its_owner_reads(file));
    assert_eq!(private, [false, true, true]);
}

#[cfg(unix)]
#[test]
fn a_link_to_a_store_others_can_read_holds_no_secret_hash() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("token");
    drop(StateStore::open_in_dir(dir.path()).unwrap());
    let db = dir.path().join("state.db");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::rename(&db, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &db).unwrap();
    let linked = StateStore::open(&db).unwrap();
    assert!(
        linked.may_hold_hash_of_secret(&target),
        "its target is private"
    );
    drop(linked);

    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o644)).unwrap();
    let linked = StateStore::open(&db).unwrap();
    assert!(!linked.may_hold_hash_of_secret(&target));
    let mode = std::fs::metadata(&elsewhere).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o644, "no mode is set through a link");
}

/// The list holds its owner, `LocalSystem` and Administrators, and is its own.
#[cfg(windows)]
#[test]
fn a_new_store_lets_in_its_owner_the_system_and_administrators_alone() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_helpers::let_every_user_read(dir.path());
    let db = dir.path().join("state.db");
    let _store = StateStore::open(&db).unwrap();

    let access = crate::file_access(&db).unwrap();

    assert!(access.protected, "{access:?}");
    let allowed: std::collections::BTreeSet<&str> =
        access.allowed.iter().map(String::as_str).collect();
    let expected = [access.owner.as_str(), "S-1-5-18", "S-1-5-32-544"];
    assert_eq!(allowed, expected.into(), "{access:?}");
}

/// Windows gives what an elevated process makes to the Administrators group,
/// which an earlier version left as it was. Whether this process is elevated is
/// what `is_root` answers there (`IsUserAnAdmin`): only such a process can make
/// the group the owner, and only such a one takes a file over from it.
/// In the directories the service uses the group keeps it, and every
/// administrator's run and the service go on recording there.
#[cfg(windows)]
#[test]
fn a_store_the_administrators_group_owns_is_this_users_outside_the_services_directories_as_root() {
    if !crate::is_root() {
        crate::test_helpers::report_skip("the process is not elevated");
        return;
    }
    const ADMINISTRATORS: &str = "S-1-5-32-544";
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let _home = crate::with_test_home_guard(elsewhere.path());
    let db = dir.path().join("state.db");
    std::fs::write(&db, "").unwrap();
    let give_away = |file: &std::path::Path| {
        let _path = crate::test_helpers::path_env_read_guard();
        let native: std::path::PathBuf = file.components().collect();
        let out = std::process::Command::new("icacls.exe")
            .arg(native)
            .args(["/setowner", "*S-1-5-32-544"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(crate::file_access(file).unwrap().owner, ADMINISTRATORS);
    };
    let kept_for_this_user = |file: &std::path::Path| {
        let access = crate::file_access(file).unwrap();
        assert_ne!(access.owner, ADMINISTRATORS, "{file:?}");
        assert!(crate::is_this_user(&access.owner), "{file:?}: {access:?}");
        assert!(
            access.allowed.contains(&access.owner),
            "{file:?}: {access:?}"
        );
        assert!(
            access.is_settled(file, &access.owner).unwrap(),
            "{file:?}: {access:?}"
        );
        assert!(crate::test_helpers::only_its_owner_reads(file), "{file:?}");
    };
    give_away(&db);

    let store = StateStore::open(&db).unwrap();

    assert!(store.may_hold_hash_of_secret(&dir.path().join("token")));
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        kept_for_this_user(&dir.path().join(name));
    }
    drop(store);

    // One already private to the group is taken over as well.
    give_away(&db);
    drop(StateStore::open(&db).unwrap());
    kept_for_this_user(&db);
    let token = dir.path().join("token");
    std::fs::write(&token, "").unwrap();
    give_away(&token);
    crate::restrict_to_owner(&token).unwrap();
    kept_for_this_user(&token);

    let program_data = dir.path().to_str().unwrap();
    let _shared = crate::with_test_dir_env("ProgramData", Some(program_data));
    let state = system_state_dir();
    assert!(state.starts_with(dir.path()), "{state:?}");
    std::fs::create_dir_all(&state).unwrap();
    let (db, token) = (state.join("state.db"), state.join("token"));
    for file in [&db, &token] {
        std::fs::write(file, "").unwrap();
        give_away(file);
    }
    let store = StateStore::open(&db).unwrap();
    crate::restrict_to_owner(&token).unwrap();
    assert!(store.may_hold_hash_of_secret(&token));
    drop(store);
    for file in [&db, &token] {
        let access = crate::file_access(file).unwrap();
        assert_eq!(access.owner, ADMINISTRATORS, "{file:?}");
        assert!(access.protected, "{file:?}: {access:?}");
        assert!(crate::test_helpers::only_its_owner_reads(file), "{file:?}");
    }
}

/// A directory cfgd did not make keeps its mode. Its files are private whoever
/// can list it, unless another user can put their own in their place.
#[cfg(unix)]
#[test]
fn an_open_directory_withholds_hashes_only_when_others_can_replace_the_store() {
    use std::os::unix::fs::PermissionsExt;
    for (mode, records) in [
        (0o700, true),
        (0o711, true),
        (0o755, true),
        (0o1777, false),
        (0o720, true),
        (0o770, false),
        (0o775, false),
        (0o707, false),
        (0o777, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();

        let store = StateStore::open_in_dir(&dir).unwrap();

        let holds = store.may_hold_hash_of_secret(&dir.join("notes.txt"));
        assert_eq!(holds, records, "{mode:o}");
        let left = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(left & 0o7777, mode);
    }
}

/// The directory the link is in is private, the one the database is in is not.
#[cfg(unix)]
#[test]
fn a_link_to_a_store_in_a_directory_others_can_write_in_holds_no_secret_hash() {
    use std::os::unix::fs::PermissionsExt;
    for (mode, records) in [(0o700, true), (0o755, true), (0o777, false)] {
        let root = tempfile::tempdir().unwrap();
        let [dir, elsewhere] = ["state", "elsewhere"].map(|name| root.path().join(name));
        for made in [&dir, &elsewhere] {
            std::fs::create_dir(made).unwrap();
        }
        drop(StateStore::open_in_dir(&elsewhere).unwrap());
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(mode)).unwrap();
        let db = dir.join("state.db");
        std::os::unix::fs::symlink(elsewhere.join("state.db"), &db).unwrap();

        let store = StateStore::open(&db).unwrap();

        let holds = store.may_hold_hash_of_secret(&dir.join("token"));
        assert_eq!(holds, records, "{mode:o}");
        let left = std::fs::metadata(&elsewhere).unwrap().permissions().mode();
        assert_eq!(left & 0o7777, mode, "no mode is set through a link");
    }
}

/// SQLite run by root gives a log it opens to the database's owner, so the one
/// it found is asked about before.
#[cfg(unix)]
#[test]
fn a_store_whose_log_another_user_made_holds_no_secret_hash_as_root() {
    if !crate::is_root() {
        return;
    }
    use std::os::unix::fs::{PermissionsExt, chown};
    const SOMEONE_ELSE: u32 = 65534;
    const THE_STORES_OWNER: u32 = 65533;
    for name in ["state.db-journal", "state.db-wal", "state.db-shm"] {
        for (store_owner, log_owner, records) in [
            (0, SOMEONE_ELSE, false),
            (THE_STORES_OWNER, SOMEONE_ELSE, false),
            (THE_STORES_OWNER, THE_STORES_OWNER, true),
            (THE_STORES_OWNER, 0, true),
            (0, 0, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            drop(StateStore::open_in_dir(dir.path()).unwrap());
            let own = |path: &std::path::Path, owner| {
                chown(path, Some(owner), Some(owner)).unwrap();
            };
            let (log, target) = (dir.path().join(name), dir.path().join("token"));
            for file in [&log, &target] {
                std::fs::write(file, "").unwrap();
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            own(&dir.path().join("state.db"), store_owner);
            own(&target, store_owner);
            own(&log, log_owner);

            let store = StateStore::open_in_dir(dir.path()).unwrap();

            let holds = store.may_hold_hash_of_secret(&target);
            assert_eq!(holds, records, "{name}: {store_owner} {log_owner}");
        }
    }
}

/// SQLite run by root gives the log it found to the database's owner, so a second
/// open finds one of root's own, which the user who made it may still hold open.
#[cfg(unix)]
#[test]
fn a_directory_another_user_owns_holds_no_secret_hash_however_often_it_opens_as_root() {
    if !crate::is_root() {
        return;
    }
    use std::os::unix::fs::{PermissionsExt, chown};
    const SOMEONE_ELSE: u32 = 65534;
    const THE_STORES_OWNER: u32 = 65533;
    for linked in [false, true] {
        for (dir_owner, store_owner, records) in [
            (SOMEONE_ELSE, 0, false),
            (SOMEONE_ELSE, THE_STORES_OWNER, false),
            (THE_STORES_OWNER, THE_STORES_OWNER, true),
            (0, THE_STORES_OWNER, true),
            (0, 0, true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let [dir, link] = ["state", "link"].map(|name| root.path().join(name));
            for made in [&dir, &link] {
                std::fs::create_dir(made).unwrap();
                std::fs::set_permissions(made, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            drop(StateStore::open_in_dir(&dir).unwrap());
            let own = |path: &std::path::Path, owner| {
                chown(path, Some(owner), Some(owner)).unwrap();
            };
            let (log, target) = (dir.join("state.db-wal"), root.path().join("token"));
            for file in [&log, &target] {
                std::fs::write(file, "").unwrap();
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            own(&dir.join("state.db"), store_owner);
            own(&target, store_owner);
            own(&log, dir_owner);
            own(&dir, dir_owner);
            let db = if linked {
                std::os::unix::fs::symlink(dir.join("state.db"), link.join("state.db")).unwrap();
                link.join("state.db")
            } else {
                dir.join("state.db")
            };

            let first = StateStore::open(&db).unwrap();
            let second = StateStore::open(&db).unwrap();

            let holds = [&first, &second].map(|store| store.may_hold_hash_of_secret(&target));
            assert_eq!(
                holds, [records; 2],
                "{dir_owner} {store_owner}, linked: {linked}"
            );
        }
    }
}

/// The mode of a directory anyone could write in is what tells the second open
/// that root's log may be another user's, so it stays until the log is gone.
#[cfg(unix)]
#[test]
fn a_directory_others_wrote_a_log_in_is_restricted_once_the_log_is_gone_as_root() {
    if !crate::is_root() {
        return;
    }
    use std::os::unix::fs::{PermissionsExt, chown};
    const SOMEONE_ELSE: u32 = 65534;
    let set_mode = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let root = tempfile::tempdir().unwrap();
    let (dir, target) = (root.path().join("state"), root.path().join("token"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(&target, "").unwrap();
    drop(StateStore::open_in_dir(&dir).unwrap());
    let log = dir.join("state.db-wal");
    std::fs::write(&log, "").unwrap();
    for (path, mode) in [(&target, 0o600), (&log, 0o600), (&dir, 0o777)] {
        set_mode(path, mode);
    }
    chown(&log, Some(SOMEONE_ELSE), Some(SOMEONE_ELSE)).unwrap();
    let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;

    let first = StateStore::open_in_dir(&dir).unwrap();
    let second = StateStore::open_in_dir(&dir).unwrap();
    let holds = [&first, &second].map(|store| store.may_hold_hash_of_secret(&target));
    assert_eq!((holds, mode()), ([false; 2], 0o777));

    drop((first, second));
    assert!(!log.exists());
    let third = StateStore::open_in_dir(&dir).unwrap();
    assert_eq!(
        (third.may_hold_hash_of_secret(&target), mode()),
        (true, 0o700)
    );
}

/// An earlier version made the directory with the umask, which lets the group
/// write on many systems, and a daemon that is running holds a log in it.
#[cfg(unix)]
#[test]
fn a_users_own_directory_is_restricted_under_a_live_store_as_non_root() {
    if crate::is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let (dir, target) = (root.path().join("state"), root.path().join("token"));
    std::fs::write(&target, "").unwrap();
    let _daemon = StateStore::open_in_dir(&dir).unwrap();
    assert!(dir.join("state.db-wal").exists());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();

    let store = StateStore::open_in_dir(&dir).unwrap();

    assert!(store.may_hold_hash_of_secret(&target));
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700);
    let warned: Vec<_> = take_exposed_stores()
        .into_iter()
        .filter(|warning| warning.contains(dir.to_str().unwrap()))
        .collect();
    assert!(warned.is_empty(), "{warned:?}");
}

/// The log appears once the directory is restricted, as one made between a look
/// and the restriction would: the look that decides comes after it.
#[cfg(unix)]
#[test]
fn a_log_that_beats_the_restriction_gives_the_directory_its_mode_back_as_root() {
    if !crate::is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("state");
    std::fs::create_dir(&dir).unwrap();
    let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let looks = std::cell::RefCell::new(Vec::new());

    let left = owner_only::restrict_dir(&dir, &dir.join("state.db"), &|| {
        looks.borrow_mut().push(mode());
        mode() == 0o700
    });

    assert_eq!(*looks.borrow(), [0o777, 0o700]);
    assert_eq!(mode(), 0o777);
    let left = left.unwrap();
    assert!(left.contains("holds a log made while"), "{left}");
}

/// A link stands in the directory's place when its mode is to be put back, which
/// is refused, and the directory is private by the next open.
#[cfg(unix)]
#[test]
fn a_directory_whose_mode_cannot_be_put_back_holds_no_secret_hash_as_root() {
    if !crate::is_root() {
        return;
    }
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let [dir, moved, target] = ["state", "moved", "token"].map(|name| root.path().join(name));
    drop(StateStore::open_in_dir(&dir).unwrap());
    std::fs::write(&target, "").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();

    let left = owner_only::restrict_dir(&dir, &dir.join("state.db"), &|| {
        let restricted = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777 == 0o700;
        if restricted {
            std::fs::rename(&dir, &moved).unwrap();
            symlink(&moved, &dir).unwrap();
        }
        restricted
    });
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&moved, &dir).unwrap();

    let left = left.unwrap();
    assert!(left.contains("its mode cannot be put back"), "{left}");
    for _ in 0..2 {
        let store = StateStore::open_in_dir(&dir).unwrap();
        assert!(!store.may_hold_hash_of_secret(&target));
    }
}

/// An earlier version left the store with the list its directory gave it.
#[cfg(windows)]
#[test]
fn a_store_with_an_inherited_entry_for_every_user_is_restricted_when_it_opens() {
    use crate::test_helpers::{let_every_user_read, only_its_owner_reads};
    const USERS: &str = "S-1-5-32-545";
    let dir = tempfile::tempdir().unwrap();
    let_every_user_read(dir.path());
    let db = dir.path().join("state.db");
    std::fs::write(&db, "").unwrap();
    let inherited = crate::file_access(&db).unwrap();
    assert!(!inherited.protected, "{inherited:?}");
    assert!(
        inherited.allowed.iter().any(|sid| sid == USERS),
        "{inherited:?}"
    );
    assert!(!inherited.keeps_others_out(&inherited.owner));

    let store = StateStore::open(&db).unwrap();

    assert!(only_its_owner_reads(&db));
    assert!(store.may_hold_hash_of_secret(&dir.path().join("token")));

    let_every_user_read(&db);
    let widened = crate::file_access(&db).unwrap();
    assert!(widened.protected, "{widened:?}");
    assert!(!widened.keeps_others_out(&widened.owner), "{widened:?}");
}

#[test]
fn refresh_managed_resource_hash_writes_only_when_the_hash_moved() {
    use super::HashRefresh;
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource(
            "file",
            "/home/.zshrc",
            "file",
            None,
            "acme",
            Some("hash1"),
            None,
        )
        .unwrap();

    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.zshrc", "hash2", "/home/.zshrc:hash2")
            .unwrap(),
        HashRefresh::Moved {
            previous_files: None
        },
        "a hash that moved is written; the row had no breakdown to hand back"
    );
    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.zshrc", "hash2", "/home/.zshrc:hash2")
            .unwrap(),
        HashRefresh::Unchanged,
        "a hash that already agrees costs no write"
    );
    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.zshrc", "hash3", "/home/.zshrc:hash3")
            .unwrap(),
        HashRefresh::Moved {
            previous_files: Some("/home/.zshrc:hash2".to_string())
        },
        "the next move hands back the breakdown the row kept"
    );

    let resources = store.managed_resources().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].last_hash.as_deref(), Some("hash3"));
    assert_eq!(
        resources[0].source, "acme",
        "the refresh touches the hash and nothing else"
    );

    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.vimrc", "hash3", "/home/.vimrc:hash3")
            .unwrap(),
        HashRefresh::Unchanged,
        "a resource with no row is left alone, never minted"
    );
    assert_eq!(store.managed_resources().unwrap().len(), 1);
}

#[test]
fn a_row_with_no_breakdown_is_backfilled_once_and_silently() {
    use super::HashRefresh;
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource(
            "file",
            "/home/.zshrc",
            "file",
            None,
            "local",
            Some("hash1"),
            None,
        )
        .unwrap();
    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.zshrc", "hash1", "/home/.zshrc:hash1")
            .unwrap(),
        HashRefresh::Backfilled,
        "the hash agrees but the breakdown was missing: stored, not news"
    );
    assert_eq!(
        store
            .refresh_managed_resource_hash("file", "/home/.zshrc", "hash1", "/home/.zshrc:hash1")
            .unwrap(),
        HashRefresh::Unchanged
    );
}

/// The package tracking row's id grammar has one producer and one reader,
/// kept as inverses: what [`package_resource_id`] mints,
/// [`split_package_resource_id`] reads back exactly. A reader guessing the
/// separator for itself (the `<mgr>:<pkg>` DRIFT grammar, say) is what let a
/// profile-declared package render as an unowned finding — this pin fails the
/// moment either side's spelling moves without the other.
#[test]
fn the_package_resource_id_and_its_split_are_inverses() {
    let id = package_resource_id("brew", "fd");
    assert_eq!(id, "brew/fd", "the recorded grammar is <manager>/<package>");
    assert_eq!(split_package_resource_id(&id), Some(("brew", "fd")));
    // The FIRST `/` is the boundary, so a package name carrying `/` keeps its tail.
    let scoped = package_resource_id("npm", "@types/node");
    assert_eq!(
        split_package_resource_id(&scoped),
        Some(("npm", "@types/node"))
    );
    // The drift grammar and a half-empty id both refuse to parse as a tracking
    // row rather than yielding a pair claiming a manager the id never named.
    assert_eq!(split_package_resource_id("brew:fd"), None);
    assert_eq!(split_package_resource_id("/fd"), None);
    assert_eq!(split_package_resource_id("brew/"), None);
}

#[test]
fn upsert_package_resource_persists_uninstall_cmd() {
    use crate::providers::OrphanedPackage;

    let store = StateStore::open_in_memory().unwrap();
    // Scripted manager package — carries a persisted uninstall command.
    store
        .upsert_package_resource(
            "widgetmgr",
            "widget",
            "local",
            None,
            Some("widgetmgr rm {package}"),
        )
        .unwrap();
    // Built-in package — no persisted command (NULL).
    store
        .upsert_package_resource("cargo", "foo", "local", None, None)
        .unwrap();

    let known: std::collections::HashSet<String> = ["cargo".to_string(), "apt".to_string()]
        .into_iter()
        .collect();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(
        orphans,
        vec![OrphanedPackage {
            manager: "widgetmgr".to_string(),
            package: "widget".to_string(),
            uninstall_cmd: Some("widgetmgr rm {package}".to_string()),
        }],
        "only the package whose manager left the known set is orphaned"
    );

    // The package row must still be queryable as a managed package.
    let ids = store.prunable_package_ids(&[]).unwrap();
    assert!(ids.contains("cargo/foo"));
    assert!(ids.contains("widgetmgr/widget"));
}

#[test]
fn upsert_package_resource_refreshes_changed_uninstall_cmd() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_package_resource(
            "widgetmgr",
            "widget",
            "local",
            None,
            Some("old rm {package}"),
        )
        .unwrap();
    // Re-install with a changed script must update the persisted command.
    store
        .upsert_package_resource(
            "widgetmgr",
            "widget",
            "local",
            None,
            Some("new rm {package}"),
        )
        .unwrap();

    let known = std::collections::HashSet::new();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(orphans.len(), 1);
    assert_eq!(
        orphans[0].uninstall_cmd.as_deref(),
        Some("new rm {package}"),
        "re-install must refresh a changed uninstall script"
    );
}

#[test]
fn orphaned_package_resources_empty_when_manager_known() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_package_resource("widgetmgr", "widget", "local", None, Some("widgetmgr rm"))
        .unwrap();

    let known: std::collections::HashSet<String> = ["widgetmgr".to_string()].into_iter().collect();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert!(
        orphans.is_empty(),
        "a package whose manager is still in the registry is not orphaned"
    );
}

#[test]
fn orphaned_package_resources_reports_null_cmd_rows() {
    let store = StateStore::open_in_memory().unwrap();
    // A custom-manager package tracked before the persisted-uninstall column
    // existed: NULL command, but still orphaned and must be reported.
    store
        .upsert_package_resource("legacymgr", "legacypkg", "local", None, None)
        .unwrap();

    let known = std::collections::HashSet::new();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].manager, "legacymgr");
    assert_eq!(orphans[0].package, "legacypkg");
    assert!(
        orphans[0].uninstall_cmd.is_none(),
        "a NULL persisted command must surface as None for the caller to warn on"
    );
}

#[test]
fn generic_upsert_managed_resource_leaves_uninstall_cmd_null() {
    let store = StateStore::open_in_memory().unwrap();
    // The generic upsert (used for files/system resources) must not touch the
    // new column — it stays NULL.
    store
        .upsert_managed_resource(
            "package",
            "widgetmgr/widget",
            "package",
            None,
            "local",
            None,
            None,
        )
        .unwrap();
    let known = std::collections::HashSet::new();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(orphans.len(), 1);
    assert!(orphans[0].uninstall_cmd.is_none());
}

#[test]
fn is_resource_managed() {
    let store = StateStore::open_in_memory().unwrap();

    assert!(!store.is_resource_managed("file", "/home/.zshrc").unwrap());

    store
        .upsert_managed_resource(
            "file",
            "/home/.zshrc",
            "file",
            None,
            "local",
            Some("hash1"),
            None,
        )
        .unwrap();

    assert!(store.is_resource_managed("file", "/home/.zshrc").unwrap());
    assert!(!store.is_resource_managed("file", "/home/.bashrc").unwrap());
    assert!(
        !store
            .is_resource_managed("package", "/home/.zshrc")
            .unwrap()
    );
}

#[test]
fn remove_managed_resource_deletes_tracked_row() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource(
            "package",
            "apt/fd-find",
            "package",
            None,
            "local",
            None,
            None,
        )
        .unwrap();
    assert!(store.is_resource_managed("package", "apt/fd-find").unwrap());

    store
        .remove_managed_resource("package", "apt/fd-find")
        .unwrap();
    assert!(!store.is_resource_managed("package", "apt/fd-find").unwrap());
}

#[test]
fn remove_managed_resource_is_idempotent_on_missing_row() {
    let store = StateStore::open_in_memory().unwrap();
    // Deleting a row that was never tracked is a no-op, not an error.
    store
        .remove_managed_resource("package", "apt/nonexistent")
        .unwrap();
}

#[test]
fn a_package_is_prunable_until_untracked_unless_a_skipped_source_owns_it() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource(
            "package",
            "apt/fd-find",
            "package",
            None,
            "local",
            None,
            None,
        )
        .unwrap();
    store
        .upsert_managed_resource(
            "package",
            "cargo/ripgrep",
            "package",
            None,
            "local",
            None,
            None,
        )
        .unwrap();
    // A non-package resource must never appear in the package id list.
    store
        .upsert_managed_resource("file", "/home/.zshrc", "file", None, "local", None, None)
        .unwrap();

    let prunable = |skipped: &[&str]| {
        let skipped: Vec<String> = skipped.iter().map(|s| s.to_string()).collect();
        let mut ids: Vec<String> = store
            .prunable_package_ids(&skipped)
            .unwrap()
            .into_iter()
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(prunable(&[]), ["apt/fd-find", "cargo/ripgrep"]);

    // One of several layers named by the row is enough to keep it.
    let layers = ["local", "acme"].join(crate::reconciler::Owner::TOKEN_SEPARATOR);
    store
        .set_resource_source("package", "cargo/ripgrep", &layers)
        .unwrap();
    assert_eq!(prunable(&["acme"]), ["apt/fd-find"]);
    assert_eq!(prunable(&["other"]), ["apt/fd-find", "cargo/ripgrep"]);

    store
        .remove_managed_resource("package", "apt/fd-find")
        .unwrap();
    assert_eq!(prunable(&[]), ["cargo/ripgrep"]);
}

#[test]
fn managed_resources_unique_constraint() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource("file", "/a", "file", None, "local", None, None)
        .unwrap();
    store
        .upsert_managed_resource("package", "/a", "package", None, "local", None, None)
        .unwrap();

    let resources = store.managed_resources().unwrap();
    assert_eq!(resources.len(), 2);
}

#[test]
fn plan_hash_is_deterministic() {
    let h1 = plan_hash("test plan data");
    let h2 = plan_hash("test plan data");
    assert_eq!(h1, h2);
    assert_ne!(h1, plan_hash("different data"));
}

#[test]
fn now_iso8601_format() {
    let ts = crate::utc_now_iso8601();
    assert!(ts.contains('T'));
    assert!(ts.ends_with('Z'));
    assert_eq!(ts.len(), 20);
}

#[test]
fn open_file_based_store() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");

    let store = StateStore::open(&db_path).unwrap();
    store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    // Reopen and verify persistence
    let store2 = StateStore::open(&db_path).unwrap();
    let last = store2.last_apply().unwrap().unwrap();
    assert_eq!(last.profile, "test");
}

/// Every `HomeDirectoryUnresolved` names the directory it could not place.
///
/// The variant carries a `role` because the two subsystems that can hit it —
/// the state store and the cache — fail for the same reason on hosts where
/// only one of them is even in play, and "no home directory found" alone
/// leaves the reader with nothing to act on. The role is a `&'static str`, so
/// only a pin can keep it in the sentence: a `#[error]` rewritten to drop the
/// interpolation still compiles.
#[test]
fn every_home_directory_unresolved_names_the_directory_it_could_not_place() {
    for role in ["state", "cache"] {
        let rendered =
            crate::errors::CfgdError::Config(crate::errors::ConfigError::HomeDirectoryUnresolved {
                role,
            })
            .to_string();
        assert!(
            rendered.contains(role),
            "the sentence must name the {role} directory: {rendered}"
        );
        assert!(
            rendered.contains("no home directory found"),
            "the sentence must say why: {rendered}"
        );
    }
}

#[cfg(unix)]
#[test]
fn open_in_dir_readonly_dir_yields_directory_not_writable_naming_path_as_non_root() {
    use std::os::unix::fs::PermissionsExt;

    // Skip under root: a 0o500 dir is still writable to uid 0, so the probe
    // (correctly) reports it writable and this case cannot be exercised.
    if crate::is_root() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    std::fs::create_dir(&state_dir).unwrap();
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    let err = match StateStore::open_in_dir(&state_dir) {
        Ok(_) => panic!("read-only state dir must error"),
        Err(e) => e,
    };
    match &err {
        crate::errors::CfgdError::State(StateError::DirectoryNotWritable { path }) => {
            assert_eq!(path, &state_dir, "error must name the unwritable state dir");
        }
        other => panic!("expected DirectoryNotWritable, got: {other}"),
    }
    assert!(
        err.to_string().contains(&state_dir.display().to_string()),
        "rendered error must name the path: {err}"
    );

    // Calling twice yields the same typed error — no partial DB / crash loop.
    let err2 = match StateStore::open_in_dir(&state_dir) {
        Ok(_) => panic!("second open also errors"),
        Err(e) => e,
    };
    assert!(matches!(
        &err2,
        crate::errors::CfgdError::State(StateError::DirectoryNotWritable { .. })
    ));

    // Restore perms so tempdir cleanup can remove the directory.
    std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}

// --- Config source state tests ---

#[test]
fn upsert_and_list_config_sources() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "git@github.com:acme/config.git",
            origin_branch: "master",
            last_commit: Some("abc123"),
            source_version: Some("2.1.0"),
            pinned_version: Some("~2"),
            last_commit_signed: None,
        })
        .unwrap();

    let sources = store.config_sources().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "acme");
    assert_eq!(sources[0].origin_url, "git@github.com:acme/config.git");
    assert_eq!(sources[0].last_commit.as_deref(), Some("abc123"));
    assert_eq!(sources[0].source_version.as_deref(), Some("2.1.0"));
    assert_eq!(sources[0].status, "active");
}

#[test]
fn config_source_by_name() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url",
            origin_branch: "main",
            last_commit: None,
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();

    let found = store.config_source_by_name("acme").unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().name, "acme");

    let not_found = store.config_source_by_name("nonexistent").unwrap();
    assert!(not_found.is_none());
}

#[test]
fn remove_config_source() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url",
            origin_branch: "main",
            last_commit: None,
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();

    store.remove_config_source("acme").unwrap();
    let sources = store.config_sources().unwrap();
    assert!(sources.is_empty());
}

#[test]
fn update_config_source_status() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url",
            origin_branch: "main",
            last_commit: None,
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();

    store
        .update_config_source_status("acme", "inactive")
        .unwrap();
    let source = store.config_source_by_name("acme").unwrap().unwrap();
    assert_eq!(source.status, "inactive");
}

#[test]
fn a_later_successful_upsert_clears_a_recorded_fetch_failure() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url",
            origin_branch: "main",
            last_commit: None,
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();
    store
        .update_config_source_status("acme", crate::state::SOURCE_STATUS_ERROR)
        .unwrap();

    // Only a successful fetch reaches the upsert, so the row must stop
    // claiming the source is broken.
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url",
            origin_branch: "main",
            last_commit: Some("abc123"),
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();

    let source = store.config_source_by_name("acme").unwrap().unwrap();
    assert_eq!(source.status, crate::state::SOURCE_STATUS_ACTIVE);
}

#[test]
fn record_source_conflict() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_source_conflict(
            "acme",
            "package",
            "git-secrets (brew)",
            "REQUIRED",
            Some("team requirement"),
        )
        .unwrap();

    // Verify the conflict was actually persisted
    let count: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM source_conflicts WHERE source_name = ?1",
            params!["acme"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "one conflict should be recorded");

    let (resource_type, resource_id, resolution, detail): (String, String, String, Option<String>) = store
            .conn
            .query_row(
                "SELECT resource_type, resource_id, resolution, detail FROM source_conflicts WHERE source_name = ?1",
                params!["acme"],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
    assert_eq!(resource_type, "package");
    assert_eq!(resource_id, "git-secrets (brew)");
    assert_eq!(resolution, "REQUIRED");
    assert_eq!(detail.as_deref(), Some("team requirement"));
}

#[test]
fn managed_resources_by_source() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource("file", "/a", "file", None, "local", None, None)
        .unwrap();
    store
        .upsert_managed_resource("file", "/b", "file", None, "acme", None, None)
        .unwrap();
    store
        .upsert_managed_resource(
            "package",
            "git-secrets",
            "package",
            None,
            "acme",
            None,
            None,
        )
        .unwrap();

    // A row several layers built together names all of them, and belongs to
    // each.
    store
        .upsert_managed_resource(
            "env-var",
            "PATH",
            "env-var",
            None,
            "local, acme",
            None,
            None,
        )
        .unwrap();
    // A name that CONTAINS another layer's name, and one carrying the
    // characters `LIKE` reads as its own wildcards.
    store
        .upsert_managed_resource("file", "/c", "file", None, "acme-dev", None, None)
        .unwrap();
    store
        .upsert_managed_resource("file", "/d", "file", None, "ac%e_1", None, None)
        .unwrap();
    // A backslash is the escape character the pattern declares, so a name
    // carrying one is the case an unescaped pattern loses outright.
    store
        .upsert_managed_resource("file", "/e", "file", None, r"ac\me", None, None)
        .unwrap();

    let acme_resources = store.managed_resources_by_source("acme").unwrap();
    assert_eq!(
        acme_resources
            .iter()
            .map(|r| r.resource_id.as_str())
            .collect::<Vec<_>>(),
        vec!["PATH", "/b", "git-secrets"],
        "the shared row belongs to acme, and no row of a layer whose name merely \
         contains `acme` does"
    );

    let local_resources = store.managed_resources_by_source("local").unwrap();
    assert_eq!(
        local_resources
            .iter()
            .map(|r| r.resource_id.as_str())
            .collect::<Vec<_>>(),
        vec!["PATH", "/a"]
    );

    let wildcards = store.managed_resources_by_source("ac%e_1").unwrap();
    assert_eq!(
        wildcards
            .iter()
            .map(|r| r.resource_id.as_str())
            .collect::<Vec<_>>(),
        vec!["/d"],
        "the wildcards in the name are matched as the characters they are"
    );

    let escaped = store.managed_resources_by_source(r"ac\me").unwrap();
    assert_eq!(
        escaped
            .iter()
            .map(|r| r.resource_id.as_str())
            .collect::<Vec<_>>(),
        vec!["/e"],
        "a name carrying the escape character still finds its own row"
    );
}

#[test]
fn upsert_config_source_updates_on_conflict() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url1",
            origin_branch: "main",
            last_commit: Some("commit1"),
            source_version: Some("1.0.0"),
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "url2",
            origin_branch: "dev",
            last_commit: Some("commit2"),
            source_version: Some("2.0.0"),
            pinned_version: Some("~2"),
            last_commit_signed: None,
        })
        .unwrap();

    let sources = store.config_sources().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].origin_url, "url2");
    assert_eq!(sources[0].origin_branch, "dev");
    assert_eq!(sources[0].last_commit.as_deref(), Some("commit2"));
    assert_eq!(sources[0].source_version.as_deref(), Some("2.0.0"));
}

// --- Pending decision tests ---

/// The resource path of every withholding decision, in row order.
fn withheld_resources(store: &StateStore) -> Vec<String> {
    store
        .withheld_decisions()
        .expect("read withholding decisions")
        .into_iter()
        .map(|d| d.resource)
        .collect()
}

#[test]
fn withheld_paths_cover_both_states_that_keep_a_resource_off_the_machine() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "k9s",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.stern",
            "recommended",
            "install",
            "st",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "files.~/.zshrc",
            "recommended",
            "install",
            "rc",
            None,
        )
        .unwrap();
    store
        .resolve_decision("packages.brew.stern", "rejected")
        .unwrap();
    store
        .resolve_decision("files.~/.zshrc", "accepted")
        .unwrap();

    let mut withheld = withheld_resources(&store);
    withheld.sort();
    assert_eq!(
        withheld,
        vec![
            "packages.brew.k9s".to_string(),
            "packages.brew.stern".to_string()
        ],
        "awaiting and declined both withhold; only an accepted decision releases its resource"
    );
}

#[test]
fn accepting_a_resource_that_was_once_rejected_releases_it() {
    // A source update re-asks about an item the operator declined earlier
    // (`docs/sources.md`: "Rejection doesn't persist across source versions"),
    // so a resource can carry a resolved rejection AND a newer decision. The
    // newest answer is the one that counts — otherwise accepting the fresh
    // decision would be silently overruled by the stale rejection.
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "v1",
            None,
        )
        .unwrap();
    store
        .resolve_decision("packages.brew.k9s", "rejected")
        .unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "v2",
            None,
        )
        .unwrap();
    assert_eq!(
        withheld_resources(&store),
        vec!["packages.brew.k9s".to_string()],
        "the fresh decision withholds while it is unanswered"
    );

    store
        .resolve_decision("packages.brew.k9s", "accepted")
        .unwrap();
    assert!(
        withheld_resources(&store).is_empty(),
        "the stale rejection must not outlive the answer that replaced it"
    );
}

#[test]
fn record_auto_accepted_resolves_the_open_row_with_auto_provenance() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.cargo.bat",
            "recommended",
            "install",
            "recommended packages.cargo.bat (from acme)",
            None,
        )
        .unwrap();
    store
        .record_auto_accepted_decision(
            "acme",
            "packages.cargo.bat",
            "recommended",
            "install",
            "recommended packages.cargo.bat (from acme) — auto-accepted: already installed",
        )
        .unwrap();

    assert!(
        withheld_resources(&store).is_empty(),
        "an auto-accepted resolution releases the resource"
    );
    let (resolution, resolved_at, summary): (Option<String>, Option<String>, String) = store
        .conn
        .query_row(
            "SELECT resolution, resolved_at, summary FROM pending_decisions
                 WHERE source = 'acme' AND resource = 'packages.cargo.bat'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        resolution.as_deref(),
        Some(super::RESOLUTION_AUTO_ACCEPTED),
        "distinguishable from an operator's `accepted`"
    );
    assert!(resolved_at.is_some());
    assert!(summary.contains("auto-accepted: already installed"));
}

#[test]
fn record_auto_accepted_with_no_open_row_inserts_once() {
    // No row existed (nothing had asked yet): the provenance still lands, as
    // an already-resolved row — and re-observing the same fact on the next
    // run is a no-op, not a history row per tick.
    let store = StateStore::open_in_memory().unwrap();
    let summary = "recommended packages.cargo.bat (from acme) — auto-accepted: already installed";
    for _ in 0..2 {
        store
            .record_auto_accepted_decision(
                "acme",
                "packages.cargo.bat",
                "recommended",
                "install",
                summary,
            )
            .unwrap();
    }

    let count: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM pending_decisions
                 WHERE source = 'acme' AND resource = 'packages.cargo.bat'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "idempotent for an unchanged observation");
    assert!(store.pending_decisions().unwrap().is_empty());
    assert!(withheld_resources(&store).is_empty());
    assert!(
        store.has_decision("acme", "packages.cargo.bat").unwrap(),
        "the provenance row exists for `status` to explain"
    );
}

#[test]
fn a_decisions_content_hash_round_trips_through_the_upsert() {
    // The migrated column, end to end: a row records the fingerprint of what
    // it asked about, an update carries the new one, and a row written without
    // a fingerprint answers "not fingerprinted" rather than "unchanged".
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "env.EDITOR",
            "recommended",
            "install",
            "v1",
            Some("h1"),
        )
        .unwrap();
    assert_eq!(
        store.pending_decisions().unwrap()[0]
            .content_hash
            .as_deref(),
        Some("h1"),
        "the row every listing surface reads carries it"
    );
    assert_eq!(
        store
            .latest_decision_content_hash("acme", "env.EDITOR")
            .unwrap(),
        Some(Some("h1".to_string()))
    );

    store
        .upsert_pending_decision(
            "acme",
            "env.EDITOR",
            "recommended",
            "install",
            "v2",
            Some("h2"),
        )
        .unwrap();
    assert_eq!(
        store
            .latest_decision_content_hash("acme", "env.EDITOR")
            .unwrap(),
        Some(Some("h2".to_string())),
        "an updated row asks about the item's current version"
    );

    store
        .upsert_pending_decision("acme", "env.PAGER", "recommended", "install", "v1", None)
        .unwrap();
    assert_eq!(
        store
            .latest_decision_content_hash("acme", "env.PAGER")
            .unwrap(),
        Some(None),
        "a row with no fingerprint is not a row that agrees"
    );
    store
        .set_decision_content_hash("acme", "env.PAGER", "h3")
        .unwrap();
    assert_eq!(
        store
            .latest_decision_content_hash("acme", "env.PAGER")
            .unwrap(),
        Some(Some("h3".to_string())),
        "the backfill stamps the row in place"
    );
    assert_eq!(
        store
            .latest_decision_content_hash("acme", "env.NEVER_ASKED")
            .unwrap(),
        None,
        "no row at all is a different answer from a row with no hash"
    );
}

#[test]
fn discarding_a_removed_source_leaves_no_lasting_exclusion() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "k9s",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "other",
            "packages.brew.bat",
            "recommended",
            "install",
            "bat",
            None,
        )
        .unwrap();

    assert_eq!(store.discard_decisions_for_source("acme").unwrap(), 1);
    assert_eq!(
        withheld_resources(&store),
        vec!["packages.brew.bat".to_string()],
        "an unsubscribed source stops withholding the paths it named"
    );
    assert_eq!(
        store.pending_decisions().unwrap().len(),
        1,
        "only the removed source's rows are gone"
    );
}

#[test]
fn upsert_and_list_pending_decisions() {
    let store = StateStore::open_in_memory().unwrap();
    let id = store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "install k9s (recommended by acme)",
            None,
        )
        .unwrap();
    assert!(id > 0);

    let decisions = store.pending_decisions().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].source, "acme");
    assert_eq!(decisions[0].resource, "packages.brew.k9s");
    assert_eq!(decisions[0].tier, "recommended");
    assert_eq!(decisions[0].action, "install");
    assert!(decisions[0].resolved_at.is_none());
}

#[test]
fn upsert_pending_decision_updates_existing() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "original summary",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "update",
            "updated summary",
            None,
        )
        .unwrap();

    let decisions = store.pending_decisions().unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].action, "update");
    assert_eq!(decisions[0].summary, "updated summary");
}

#[test]
fn resolve_decision_by_resource() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "k9s",
            None,
        )
        .unwrap();

    let resolved = store
        .resolve_decision("packages.brew.k9s", "accepted")
        .unwrap();
    assert!(resolved);

    let pending = store.pending_decisions().unwrap();
    assert!(pending.is_empty());
}

#[test]
fn resolve_decision_nonexistent_returns_false() {
    let store = StateStore::open_in_memory().unwrap();
    let resolved = store
        .resolve_decision("nonexistent.resource", "accepted")
        .unwrap();
    assert!(!resolved);
}

#[test]
fn resolve_decisions_for_source() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.k9s",
            "recommended",
            "install",
            "k9s",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "acme",
            "packages.brew.stern",
            "recommended",
            "install",
            "stern",
            None,
        )
        .unwrap();
    store
        .upsert_pending_decision(
            "other",
            "packages.brew.bat",
            "optional",
            "install",
            "bat",
            None,
        )
        .unwrap();

    let count = store
        .resolve_decisions_for_source("acme", "accepted")
        .unwrap();
    assert_eq!(count, 2);

    let pending = store.pending_decisions().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].source, "other");
}

#[test]
fn resolve_all_decisions() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision("a", "r1", "recommended", "install", "s1", None)
        .unwrap();
    store
        .upsert_pending_decision("b", "r2", "optional", "install", "s2", None)
        .unwrap();

    let count = store.resolve_all_decisions("accepted").unwrap();
    assert_eq!(count, 2);

    let pending = store.pending_decisions().unwrap();
    assert!(pending.is_empty());
}

#[test]
fn pending_decisions_for_source() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_pending_decision("acme", "r1", "recommended", "install", "s1", None)
        .unwrap();
    store
        .upsert_pending_decision("other", "r2", "optional", "install", "s2", None)
        .unwrap();

    let acme = store.pending_decisions_for_source("acme").unwrap();
    assert_eq!(acme.len(), 1);
    assert_eq!(acme[0].resource, "r1");
}

// --- Source config hash tests ---

#[test]
fn set_and_get_source_config_hash() {
    let store = StateStore::open_in_memory().unwrap();
    store.set_source_config_hash("acme", "hash123").unwrap();

    let hash = store.source_config_hash("acme").unwrap().unwrap();
    assert_eq!(hash.config_hash, "hash123");
}

#[test]
fn source_config_hash_upsert() {
    let store = StateStore::open_in_memory().unwrap();
    store.set_source_config_hash("acme", "hash1").unwrap();
    store.set_source_config_hash("acme", "hash2").unwrap();

    let hash = store.source_config_hash("acme").unwrap().unwrap();
    assert_eq!(hash.config_hash, "hash2");
}

#[test]
fn source_config_hash_not_found() {
    let store = StateStore::open_in_memory().unwrap();
    let hash = store.source_config_hash("nonexistent").unwrap();
    assert!(hash.is_none());
}

#[test]
fn remove_source_config_hash() {
    let store = StateStore::open_in_memory().unwrap();
    store.set_source_config_hash("acme", "hash1").unwrap();
    store.remove_source_config_hash("acme").unwrap();

    let hash = store.source_config_hash("acme").unwrap();
    assert!(hash.is_none());
}

#[test]
fn file_backup_store_and_retrieve() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    let state = crate::FileState {
        content: b"original content".to_vec(),
        content_hash: "abc123".to_string(),
        permissions: Some(0o644),
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };

    store
        .store_file_backup(apply_id, "/home/user/.bashrc", &state)
        .unwrap();

    let backup = store
        .get_file_backup(apply_id, "/home/user/.bashrc")
        .unwrap()
        .unwrap();
    assert_eq!(backup.content, b"original content");
    assert_eq!(backup.content_hash, "abc123");
    assert_eq!(backup.permissions, Some(0o644));
    assert!(!backup.was_symlink);
    assert!(!backup.oversized);
}

#[test]
fn file_backup_symlink() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    let state = crate::FileState {
        content: Vec::new(),
        content_hash: String::new(),
        permissions: None,
        is_symlink: true,
        symlink_target: Some(PathBuf::from("/etc/original")),
        oversized: false,
    };

    store
        .store_file_backup(apply_id, "/home/user/link", &state)
        .unwrap();

    let backup = store
        .get_file_backup(apply_id, "/home/user/link")
        .unwrap()
        .unwrap();
    assert!(backup.was_symlink);
    assert_eq!(backup.symlink_target.unwrap(), "/etc/original");
}

#[test]
fn get_apply_backups_returns_all() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    for i in 0..3 {
        let state = crate::FileState {
            content: format!("content {}", i).into_bytes(),
            content_hash: format!("hash{}", i),
            permissions: Some(0o644),
            is_symlink: false,
            symlink_target: None,
            oversized: false,
        };
        store
            .store_file_backup(apply_id, &format!("/file{}", i), &state)
            .unwrap();
    }

    let backups = store.get_apply_backups(apply_id).unwrap();
    assert_eq!(backups.len(), 3);
}

#[test]
fn the_displaced_backup_is_the_newest_content_cfgd_did_not_write() {
    let text = |content: &str| crate::FileState {
        content: content.as_bytes().to_vec(),
        content_hash: crate::sha256_hex(content.as_bytes()),
        permissions: Some(0o644),
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    // Each apply records what it found and what it left.
    let displaced = |applies: &[(Option<&str>, &str)]| {
        let store = StateStore::open_in_memory().unwrap();
        for (found, left) in applies {
            let id = store
                .record_apply("test", "hash", ApplyStatus::Success, None)
                .unwrap();
            match found {
                Some(content) => store.store_file_backup(id, "/h/f", &text(content)).unwrap(),
                None => store.store_absent_backup(id, "/h/f").unwrap(),
            }
            store.store_file_backup(id, "/h/f", &text(left)).unwrap();
        }
        store
            .displaced_backup_for_path("/h/f")
            .unwrap()
            .map(|b| b.existed.then(|| String::from_utf8(b.content).unwrap()))
    };

    assert_eq!(displaced(&[]), None);
    assert_eq!(displaced(&[(None, "v1")]), Some(None));
    assert_eq!(displaced(&[(None, "v1"), (Some("v1"), "v2")]), Some(None));
    assert_eq!(
        displaced(&[(Some("mine"), "v1"), (Some("v1"), "v2")]),
        Some(Some("mine".into()))
    );
    // The file was given back, edited, and managed again.
    assert_eq!(
        displaced(&[(Some("mine"), "v1"), (Some("mine, edited"), "v2")]),
        Some(Some("mine, edited".into()))
    );
}

/// Applies recorded by a version that kept nothing of a pruned one, and no
/// record of a rollback between them.
#[test]
fn content_cfgd_deployed_is_never_taken_for_the_users() {
    // One row per apply: what it found and what it left. The journal has the
    // applies before them writing the file.
    let displaced = |earlier: usize, applies: &[(&str, &str)]| {
        let store = StateStore::open_in_memory().unwrap();
        let apply = || {
            store
                .record_apply("test", "hash", ApplyStatus::Success, None)
                .unwrap()
        };
        for _ in 0..earlier {
            let entry = store
                .journal_begin(apply(), 0, "files", "file", "/file", None)
                .unwrap();
            store.journal_complete(entry, 0, None, None).unwrap();
        }
        let state = |content: &str| crate::FileState {
            content: content.as_bytes().to_vec(),
            content_hash: crate::sha256_hex(content.as_bytes()),
            permissions: Some(0o644),
            is_symlink: false,
            symlink_target: None,
            oversized: false,
        };
        for (found, left) in applies {
            let id = apply();
            store.store_file_backup(id, "/file", &state(found)).unwrap();
            store.store_file_backup(id, "/file", &state(left)).unwrap();
        }
        store
            .displaced_backup_for_path("/file")
            .map(|record| String::from_utf8(record.unwrap().content).unwrap())
    };

    // A rollback between the two put `v1` back.
    let rolled_back = [("mine", "v1"), ("v1", "v2"), ("v1", "v3")];
    assert_eq!(displaced(0, &rolled_back).unwrap(), "mine");

    let pruned = [("v1", "v2"), ("v2", "v1"), ("v1", "v3")];
    let Err(e) = displaced(1, &pruned) else {
        panic!("`v1` is content cfgd deployed");
    };
    assert!(e.to_string().contains("cfgd deployed"), "{e}");

    // With nothing before them, the same rows are a file taken into the config.
    assert_eq!(displaced(0, &pruned).unwrap(), "v1");
    // The first apply left what it found, as adopting a file does.
    let adopted = [("mine", "mine"), ("mine", "v2")];
    assert_eq!(displaced(1, &adopted).unwrap(), "mine");
}

#[cfg(unix)]
#[test]
fn an_upgrade_takes_the_env_files_already_written_for_the_machines_own() {
    let dir = tempfile::tempdir().unwrap();
    let linked = dir.path().join("linked");
    std::os::unix::fs::symlink(dir.path(), &linked).unwrap();
    let db = dir.path().join("state.db");
    let store = StateStore::open(&db).unwrap();
    let id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();
    for (kind, file) in [("env", "env.fish"), ("file", "conf")] {
        let path = crate::to_posix_string(linked.join(file));
        let entry = store
            .journal_begin(id, 0, "env", kind, &path, None)
            .unwrap();
        store.journal_complete(entry, 0, None, None).unwrap();
    }
    rewind_schema_version(&store, 35);
    drop(store);

    let store = StateStore::open(&db).unwrap();
    store
        .check_recorded_place(&linked.join("env.fish"), &[])
        .unwrap();
    let refused = store
        .check_recorded_place(&linked.join("conf"), &[])
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("no record of what delivered it")
    );
}

#[test]
fn a_link_an_earlier_apply_left_is_not_displaced_content() {
    let link = |content: &str| crate::FileState {
        content: content.as_bytes().to_vec(),
        content_hash: if content.is_empty() {
            String::new()
        } else {
            crate::sha256_hex(content.as_bytes())
        },
        permissions: None,
        is_symlink: true,
        symlink_target: Some("/cache/f".into()),
        oversized: false,
    };
    let store = StateStore::open_in_memory().unwrap();
    for found in [None, Some(link(""))] {
        let id = store
            .record_apply("test", "hash", ApplyStatus::Success, None)
            .unwrap();
        match found {
            Some(state) => store.store_file_backup(id, "/h/f", &state).unwrap(),
            None => store.store_absent_backup(id, "/h/f").unwrap(),
        }
        store.store_file_backup(id, "/h/f", &link("body")).unwrap();
    }
    let displaced = store.displaced_backup_for_path("/h/f").unwrap().unwrap();
    assert!(!displaced.existed);
}

#[test]
fn journal_lifecycle() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    let j1 = store
        .journal_begin(apply_id, 0, "files", "create", "/home/user/.bashrc", None)
        .unwrap();
    store
        .journal_complete(j1, 0, Some("hash123"), None)
        .unwrap();

    let j2 = store
        .journal_begin(apply_id, 1, "files", "update", "/home/user/.zshrc", None)
        .unwrap();
    store.journal_fail(j2, 1, "permission denied").unwrap();

    // Script action with captured output
    let j3 = store
        .journal_begin(apply_id, 2, "scripts", "run", "setup.sh", None)
        .unwrap();
    store
        .journal_complete(j3, 2, None, Some("installed deps\nall good"))
        .unwrap();

    // journal_entries returns all entries (ordered by action_index), including
    // failed ones, and preserves per-action status + captured script output.
    let all = store.journal_entries(apply_id).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].resource_id, "/home/user/.bashrc");
    assert_eq!(all[0].status, "completed");
    assert!(all[0].script_output.is_none());
    assert_eq!(all[1].status, "failed");
    assert_eq!(all[2].resource_id, "setup.sh");
    assert_eq!(all[2].status, "completed");
    assert_eq!(
        all[2].script_output.as_deref(),
        Some("installed deps\nall good")
    );
}

#[test]
fn module_file_manifest_crud() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    store
        .upsert_module_file(
            "nvim",
            "/home/user/.config/nvim/init.lua",
            "hash1",
            "Copy",
            apply_id,
        )
        .unwrap();
    store
        .upsert_module_file(
            "nvim",
            "/home/user/.config/nvim/lazy.lua",
            "hash2",
            "Copy",
            apply_id,
        )
        .unwrap();

    let files = store.module_deployed_files("nvim").unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].file_path, "/home/user/.config/nvim/init.lua");

    // Upsert updates existing
    store
        .upsert_module_file(
            "nvim",
            "/home/user/.config/nvim/init.lua",
            "newhash",
            "Symlink",
            apply_id,
        )
        .unwrap();
    let files = store.module_deployed_files("nvim").unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].content_hash, "newhash");
    assert_eq!(files[0].strategy, "Symlink");

    // The path lookup answers without naming the owning module: a
    // classification asking "did cfgd put this here" has the path and nothing
    // else.
    assert!(
        store
            .is_module_deployed_file("/home/user/.config/nvim/lazy.lua")
            .unwrap()
    );
    assert!(
        !store
            .is_module_deployed_file("/home/user/.config/nvim/never.lua")
            .unwrap()
    );

    // Delete all
    store.delete_module_files("nvim").unwrap();
    let files = store.module_deployed_files("nvim").unwrap();
    assert!(files.is_empty());
    assert!(
        !store
            .is_module_deployed_file("/home/user/.config/nvim/init.lua")
            .unwrap(),
        "a removed module's files stop being cfgd's"
    );
}

/// One apply that finds `found` at `/file` (nothing when `None`) and leaves
/// `left` there, then prunes to the last two applies.
fn apply_and_prune(store: &StateStore, found: Option<&str>, left: &str) {
    let state = |content: &str| crate::FileState {
        content: content.as_bytes().to_vec(),
        content_hash: crate::sha256_hex(content.as_bytes()),
        permissions: Some(0o644),
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    let id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();
    match found {
        Some(found) => store.store_file_backup(id, "/file", &state(found)),
        None => store.store_absent_backup(id, "/file"),
    }
    .unwrap();
    store.store_file_backup(id, "/file", &state(left)).unwrap();
    store.prune_old_backups(2).unwrap();
}

#[test]
fn pruning_keeps_what_a_managed_file_replaced() {
    let other_apply = |store: &StateStore| {
        store
            .record_apply("test", "hash", ApplyStatus::Success, None)
            .unwrap();
        store.prune_old_backups(2).unwrap();
    };
    for (first, theirs) in [(Some("mine"), None), (None, None), (None, Some("theirs"))] {
        let store = StateStore::open_in_memory().unwrap();
        store
            .upsert_managed_resource("file", "/file", "file", None, "acme", None, None)
            .unwrap();
        let displaced = || {
            let record = store.displaced_backup_for_path("/file").unwrap().unwrap();
            record
                .existed
                .then(|| String::from_utf8(record.content).unwrap())
        };
        apply_and_prune(&store, first, "v0");
        assert_eq!(displaced().as_deref(), first);
        for n in 1..=6 {
            apply_and_prune(&store, Some(&format!("v{}", n - 1)), &format!("v{n}"));
            assert_eq!(displaced().as_deref(), first, "after apply {n}");
        }
        let mut expected = first;
        if theirs.is_some() {
            apply_and_prune(&store, theirs, "v7");
            expected = theirs;
            assert_eq!(displaced().as_deref(), expected);
        }
        let deployed = store.deployed_hash_for_path("/file").unwrap();
        for _ in 0..4 {
            other_apply(&store);
            assert_eq!(displaced().as_deref(), expected);
            assert_eq!(store.deployed_hash_for_path("/file").unwrap(), deployed);
        }
        let rows: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM file_backups", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0, "every apply that wrote the file is pruned");
        assert_eq!(store.recorded_paths_under("/").unwrap(), ["/file"]);

        store.remove_managed_resource("file", "/file").unwrap();
        other_apply(&store);
        assert!(store.displaced_backup_for_path("/file").unwrap().is_none());
    }
}

#[test]
fn pruning_keeps_originals_inside_a_managed_directory_only() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_managed_resource("file", "/app", "file", None, "acme", None, None)
        .unwrap();
    let apply = || {
        let id = store.record_apply("test", "hash", ApplyStatus::Success, None);
        id.unwrap()
    };
    let id = apply();
    for path in ["/app", "/app/a", "/app/lua/a", "/apple", "/", "/ap"] {
        store.store_absent_backup(id, path).unwrap();
    }
    for _ in 0..2 {
        apply();
        store.prune_old_backups(1).unwrap();
    }
    let kept: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(DISTINCT file_path) FROM pruned_backups",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 3);
    assert_eq!(
        store.recorded_paths_under("/app").unwrap(),
        ["/app/a", "/app/lua/a"]
    );
}

#[test]
fn prune_old_backups_keeps_recent() {
    let store = StateStore::open_in_memory().unwrap();

    // Create 5 applies with backups
    for i in 0..5 {
        let apply_id = store
            .record_apply("test", &format!("hash{}", i), ApplyStatus::Success, None)
            .unwrap();
        let state = crate::FileState {
            content: format!("content {}", i).into_bytes(),
            content_hash: format!("hash{}", i),
            permissions: Some(0o644),
            is_symlink: false,
            symlink_target: None,
            oversized: false,
        };
        store.store_file_backup(apply_id, "/file", &state).unwrap();
    }

    // Prune keeping last 2
    let pruned = store.prune_old_backups(2).unwrap();
    assert_eq!(pruned, 3);

    // Only 2 backups remain
    let all: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM file_backups", [], |row| row.get(0))
        .unwrap();
    assert_eq!(all, 2);
}

#[test]
fn update_apply_status_works() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    store
        .update_apply_status(apply_id, ApplyStatus::Partial, Some("{\"failed\":1}"))
        .unwrap();

    let record = store.last_apply().unwrap().unwrap();
    assert_eq!(record.status, ApplyStatus::Partial);
    assert_eq!(record.summary.unwrap(), "{\"failed\":1}");
}

#[test]
fn schema_version_advances_to_migration_count() {
    let store = StateStore::open_in_memory().unwrap();
    let version = store.schema_version().unwrap();
    assert_eq!(
        version,
        super::MIGRATIONS.len(),
        "open must run every migration and advance schema_version to the count"
    );
}

#[test]
fn migration_adds_uninstall_cmd_column() {
    // Assert the column exists by writing and reading it back through the
    // package-resource helper, rather than pinning a fragile version number.
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_package_resource("widgetmgr", "widget", "local", None, Some("widgetmgr rm"))
        .unwrap();
    let known = std::collections::HashSet::new();
    let orphans = store.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].uninstall_cmd.as_deref(), Some("widgetmgr rm"));
}

// --- Compliance snapshot tests ---

fn make_test_snapshot() -> crate::compliance::ComplianceSnapshot {
    crate::compliance::ComplianceSnapshot {
        timestamp: crate::utc_now_iso8601(),
        machine: crate::compliance::MachineInfo {
            hostname: "test-host".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        profile: "default".into(),
        sources: vec!["local".into()],
        checks: vec![
            crate::compliance::ComplianceCheck {
                category: "file".into(),
                target: Some("/home/user/.zshrc".into()),
                status: crate::compliance::ComplianceStatus::Compliant,
                detail: Some("present".into()),
                ..Default::default()
            },
            crate::compliance::ComplianceCheck {
                category: "package".into(),
                name: Some("ripgrep".into()),
                status: crate::compliance::ComplianceStatus::Violation,
                detail: Some("not installed".into()),
                ..Default::default()
            },
            crate::compliance::ComplianceCheck {
                category: "system".into(),
                key: Some("shell".into()),
                status: crate::compliance::ComplianceStatus::Warning,
                detail: Some("no configurator".into()),
                ..Default::default()
            },
        ],
        summary: crate::compliance::ComplianceSummary {
            compliant: 1,
            warning: 1,
            violation: 1,
        },
    }
}

#[test]
fn compliance_snapshot_roundtrip() {
    let store = StateStore::open_in_memory().unwrap();
    let snapshot = make_test_snapshot();

    let (json, hash) = crate::compliance::snapshot_content_hash(&snapshot).unwrap();

    store.store_compliance_snapshot(&snapshot).unwrap();

    // The stored hash is the content digest of the stored JSON — the invariant
    // migration 14's rehash statement restores for rows written earlier.
    let latest = store.latest_compliance_hash().unwrap().unwrap();
    assert_eq!(latest, hash);
    assert_eq!(
        latest,
        crate::compliance::snapshot_json_content_hash(&json).unwrap()
    );

    // Retrieve full snapshot by history
    let history = store.compliance_history(None, 10).unwrap();
    assert_eq!(history.len(), 1);
    let row = &history[0];
    assert_eq!(row.compliant, 1);
    assert_eq!(row.warning, 1);
    assert_eq!(row.violation, 1);

    // Retrieve by ID
    let retrieved = store.get_compliance_snapshot(row.id).unwrap().unwrap();
    assert_eq!(retrieved.profile, "default");
    assert_eq!(retrieved.checks.len(), 3);
    assert_eq!(retrieved.summary.compliant, 1);
}

#[test]
fn compliance_latest_hash_empty() {
    let store = StateStore::open_in_memory().unwrap();
    assert!(store.latest_compliance_hash().unwrap().is_none());
}

#[test]
fn compliance_latest_hash_returns_most_recent() {
    let store = StateStore::open_in_memory().unwrap();

    let mut s1 = make_test_snapshot();
    s1.timestamp = "2026-01-01T00:00:00Z".into();
    store.store_compliance_snapshot(&s1).unwrap();

    let mut s2 = make_test_snapshot();
    s2.timestamp = "2026-01-02T00:00:00Z".into();
    store.store_compliance_snapshot(&s2).unwrap();

    let latest = store.latest_compliance_hash().unwrap().unwrap();
    assert_eq!(
        latest,
        crate::compliance::snapshot_content_hash(&s2).unwrap().1
    );
}

#[test]
fn compliance_prune_removes_old_snapshots() {
    let store = StateStore::open_in_memory().unwrap();

    let mut s1 = make_test_snapshot();
    s1.timestamp = "2026-01-01T00:00:00Z".into();
    store.store_compliance_snapshot(&s1).unwrap();

    let mut s2 = make_test_snapshot();
    s2.timestamp = "2026-01-15T00:00:00Z".into();
    store.store_compliance_snapshot(&s2).unwrap();

    let mut s3 = make_test_snapshot();
    s3.timestamp = "2026-02-01T00:00:00Z".into();
    store.store_compliance_snapshot(&s3).unwrap();

    // Prune everything before Feb
    let deleted = store
        .prune_compliance_snapshots("2026-02-01T00:00:00Z")
        .unwrap();
    assert_eq!(deleted, 2);

    let history = store.compliance_history(None, 10).unwrap();
    assert_eq!(history.len(), 1);
}

#[test]
fn compliance_history_with_since() {
    let store = StateStore::open_in_memory().unwrap();

    let mut s1 = make_test_snapshot();
    s1.timestamp = "2026-01-01T00:00:00Z".into();
    store.store_compliance_snapshot(&s1).unwrap();

    let mut s2 = make_test_snapshot();
    s2.timestamp = "2026-01-10T00:00:00Z".into();
    store.store_compliance_snapshot(&s2).unwrap();

    let mut s3 = make_test_snapshot();
    s3.timestamp = "2026-01-20T00:00:00Z".into();
    store.store_compliance_snapshot(&s3).unwrap();

    let history = store
        .compliance_history(Some("2026-01-05T00:00:00Z"), 10)
        .unwrap();
    assert_eq!(history.len(), 2);
}

#[test]
fn compliance_get_nonexistent() {
    let store = StateStore::open_in_memory().unwrap();
    assert!(store.get_compliance_snapshot(999).unwrap().is_none());
}

// --- Module state CRUD ---

#[test]
fn module_state_upsert_and_retrieve() {
    let store = StateStore::open_in_memory().unwrap();

    // Create apply records first (foreign key constraint)
    let apply1 = store
        .record_apply("default", "h1", ApplyStatus::Success, None)
        .unwrap();

    store
        .upsert_module_state(
            "nvim",
            Some(apply1),
            "pkg-hash-1",
            "file-hash-1",
            None,
            "installed",
        )
        .unwrap();
    store
        .upsert_module_state(
            "tmux",
            None,
            "pkg-hash-2",
            "file-hash-2",
            Some("https://github.com/example/tmux.git@abc123"),
            "installed",
        )
        .unwrap();

    let states = store.module_states().unwrap();
    assert_eq!(states.len(), 2);
    // Ordered by module_name
    assert_eq!(states[0].module_name, "nvim");
    assert_eq!(states[0].packages_hash, "pkg-hash-1");
    assert_eq!(states[0].files_hash, "file-hash-1");
    assert_eq!(states[0].status, "installed");
    assert_eq!(states[0].last_applied, Some(apply1));
    assert!(states[0].git_sources.is_none());

    assert_eq!(states[1].module_name, "tmux");
    assert!(states[1].last_applied.is_none());
    assert_eq!(
        states[1].git_sources.as_deref(),
        Some("https://github.com/example/tmux.git@abc123")
    );
}

#[test]
fn module_state_by_name_found_and_not_found() {
    let store = StateStore::open_in_memory().unwrap();

    let apply_id = store
        .record_apply("default", "h", ApplyStatus::Success, None)
        .unwrap();

    store
        .upsert_module_state("shell", Some(apply_id), "h1", "h2", None, "installed")
        .unwrap();

    let found = store.module_state_by_name("shell").unwrap();
    assert!(found.is_some());
    let rec = found.unwrap();
    assert_eq!(rec.module_name, "shell");
    assert_eq!(rec.last_applied, Some(apply_id));

    let not_found = store.module_state_by_name("nonexistent").unwrap();
    assert!(not_found.is_none());
}

#[test]
fn module_state_upsert_updates_on_conflict() {
    let store = StateStore::open_in_memory().unwrap();

    let apply1 = store
        .record_apply("default", "h1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("default", "h2", ApplyStatus::Success, None)
        .unwrap();

    store
        .upsert_module_state(
            "nvim",
            Some(apply1),
            "old-pkg",
            "old-file",
            None,
            "installed",
        )
        .unwrap();
    store
        .upsert_module_state("nvim", Some(apply2), "new-pkg", "new-file", None, "updated")
        .unwrap();

    let states = store.module_states().unwrap();
    assert_eq!(
        states.len(),
        1,
        "upsert should update, not insert duplicate"
    );
    assert_eq!(states[0].packages_hash, "new-pkg");
    assert_eq!(states[0].files_hash, "new-file");
    assert_eq!(states[0].status, "updated");
    assert_eq!(states[0].last_applied, Some(apply2));
}

#[test]
fn module_state_upsert_with_none_preserves_last_applied() {
    let store = StateStore::open_in_memory().unwrap();

    let apply1 = store
        .record_apply("default", "h1", ApplyStatus::Success, None)
        .unwrap();
    store
        .upsert_module_state(
            "nvim",
            Some(apply1),
            "pkg-hash",
            "file-hash",
            None,
            "installed",
        )
        .unwrap();

    // A converged-module record carries no fresh apply id; it must not erase
    // the timestamp a prior real apply recorded.
    store
        .upsert_module_state("nvim", None, "pkg-hash", "file-hash", None, "installed")
        .unwrap();

    let rec = store.module_state_by_name("nvim").unwrap().unwrap();
    assert_eq!(rec.last_applied, Some(apply1));
}

#[test]
fn module_state_remove() {
    let store = StateStore::open_in_memory().unwrap();

    store
        .upsert_module_state("nvim", None, "h1", "h2", None, "installed")
        .unwrap();
    store
        .upsert_module_state("tmux", None, "h3", "h4", None, "installed")
        .unwrap();

    assert_eq!(store.module_states().unwrap().len(), 2);

    store.remove_module_state("nvim").unwrap();
    let states = store.module_states().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].module_name, "tmux");

    // Removing nonexistent module should not error
    store.remove_module_state("nonexistent").unwrap();
    assert_eq!(store.module_states().unwrap().len(), 1);
}

// --- record_source_apply ---

#[test]
fn record_source_apply_links_to_source() {
    let store = StateStore::open_in_memory().unwrap();

    // Create a source first
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "https://github.com/acme/config.git",
            origin_branch: "main",
            last_commit: None,
            source_version: None,
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();

    // Record an apply
    let apply_id = store
        .record_apply("default", "plan-hash-1", ApplyStatus::Success, None)
        .unwrap();
    store
        .record_source_apply("acme", apply_id, "abc123def")
        .unwrap();

    // Verify the source exists and was linked
    let source = store.config_source_by_name("acme").unwrap();
    assert!(source.is_some());
}

#[test]
fn record_source_apply_nonexistent_source_is_noop() {
    let store = StateStore::open_in_memory().unwrap();

    let apply_id = store
        .record_apply("default", "plan-hash-1", ApplyStatus::Success, None)
        .unwrap();

    // Recording for a nonexistent source should be a no-op (not an error)
    store
        .record_source_apply("nonexistent", apply_id, "abc123")
        .unwrap();

    // Verify no rows were inserted into source_applies
    let count: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM source_applies", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        count, 0,
        "no source_applies row should exist for nonexistent source"
    );

    // Verify the source still doesn't exist
    let source = store.config_source_by_name("nonexistent").unwrap();
    assert!(source.is_none(), "nonexistent source should not be created");
}

#[test]
fn remove_config_source_after_apply_cascades_source_applies() {
    // An apply records a source_applies row referencing the source. Removing the
    // source must succeed and cascade-delete that row. Before source_id gained
    // ON DELETE CASCADE the bare DELETE on config_sources failed the foreign-key
    // check (foreign_keys=ON), so `source remove`/`source replace` died after any
    // apply — and the cfgd.yaml mutation had already landed, leaving config and
    // state inconsistent.
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_config_source(&ConfigSourceUpsert {
            name: "acme",
            origin_url: "https://example.invalid/acme",
            origin_branch: "master",
            last_commit: Some("abc123"),
            source_version: Some("1.0.0"),
            pinned_version: None,
            last_commit_signed: None,
        })
        .unwrap();
    let apply_id = store
        .record_apply("default", "plan-hash-1", ApplyStatus::Success, None)
        .unwrap();
    store
        .record_source_apply("acme", apply_id, "abc123")
        .unwrap();

    let before: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM source_applies", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        before, 1,
        "the apply should have linked a source_applies row"
    );

    // Previously returned a FOREIGN KEY constraint error.
    store.remove_config_source("acme").unwrap();

    assert!(
        store.config_source_by_name("acme").unwrap().is_none(),
        "the source row must be gone"
    );
    let after: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM source_applies", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        after, 0,
        "source_applies rows must cascade-delete when their source is removed"
    );
}

#[test]
fn migration_6_rebuilds_source_applies_preserving_rows_and_enabling_cascade() {
    // The upgrade path: an existing pre-fix DB (schema_version 5) has a
    // source_applies row whose FK lacks ON DELETE CASCADE. Reopening runs
    // migration 6, which must (a) preserve the existing row through the table
    // rebuild and (b) leave the FK with ON DELETE CASCADE so removal works.
    //
    // The fixture REPLAYS the first five migrations rather than declaring the
    // schema by hand, because reopening replays the entire tail and a later
    // migration touching a table the hand-written DDL forgot would fail on a
    // shape no real version-5 database has. Replaying is also what produces the
    // cascade-less `source_applies` this test is about — migration 6 is the one
    // that adds ON DELETE CASCADE.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for migration in &MIGRATIONS[..5] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute_batch(
            "UPDATE schema_version SET version = 5;
             INSERT INTO config_sources (id, name, origin_url) VALUES (1, 'acme', 'u');
             INSERT INTO applies (id, timestamp, profile, plan_hash, status)
                VALUES (1, 't', 'default', 'h', 'success');
             INSERT INTO source_applies (id, source_id, apply_id, source_commit)
                VALUES (7, 1, 1, 'abc123');",
        )
        .unwrap();
    }

    // Reopen — runs migration 6 (the rebuild).
    let store = StateStore::open(&path).unwrap();

    // (a) the existing row survived, identity intact.
    let row: (i64, i64, String) = store
        .conn
        .query_row(
            "SELECT id, source_id, source_commit FROM source_applies",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (7, 1, "abc123".to_string()),
        "row must survive rebuild"
    );

    // (b) the FK now cascades: removing the source drops its source_applies row.
    store.remove_config_source("acme").unwrap();
    let after: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM source_applies", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, 0, "migration 6 must enable ON DELETE CASCADE");
}

#[test]
fn migration_9_drops_stale_managed_resource_ids_and_apply_recreates_them() {
    use crate::providers::ProviderRegistry;
    use crate::reconciler::{
        Action, ModuleAction, ModuleActionKind, Phase, PhaseName, Plan, ReconcileContext,
        Reconciler,
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    // Seed rows in the shapes the old id derivations produced, then wind
    // schema_version back one step so reopening replays the sweep migration.
    // Building the pre-migration schema by hand instead would duplicate every
    // earlier migration's DDL and rot the moment one of them changes.
    {
        let store = StateStore::open(&path).unwrap();
        // Every module collapsed onto the bare verb, so the module name was lost.
        store
            .upsert_managed_resource("module", "script", "module", None, "local", None, None)
            .unwrap();
        // Truncated at the colon inside the script body.
        store
            .upsert_managed_resource(
                "Running script",
                " curl https",
                "Running script",
                None,
                "local",
                None,
                None,
            )
            .unwrap();
        // Truncated at the colon inside the configurator value.
        store
            .upsert_managed_resource(
                "system",
                "path.value (a",
                "system",
                None,
                "local",
                None,
                None,
            )
            .unwrap();
        // Native-separator secret key, as a Windows host would have written it.
        store
            .upsert_managed_resource(
                "secret",
                r"C:\Users\me\.env",
                "secret",
                None,
                "local",
                None,
                None,
            )
            .unwrap();
        // Every manager's bootstrap/skip collapsed onto the bare verb, losing
        // the manager name. These go through upsert_managed_resource, so they
        // carry no uninstall_cmd.
        store
            .upsert_managed_resource("package", "skip", "package", None, "local", None, None)
            .unwrap();
        store
            .upsert_managed_resource("package", "bootstrap", "package", None, "local", None, None)
            .unwrap();
        // A real package row must NOT be swept — it is the one shape carrying an
        // uninstall_cmd that cannot be re-derived once its manager leaves config.
        store
            .upsert_package_resource("widgetmgr", "widget", "local", None, Some("widgetmgr rm"))
            .unwrap();
        // Hardcoded, not `MIGRATIONS.len() - 1`: this test means "replay the
        // id-shape sweep", so appending a later migration must not silently
        // re-point it at the new tail.
        rewind_schema_version(&store, 8);
    }

    let state = StateStore::open(&path).unwrap();

    let swept = state.managed_resources().unwrap();
    assert!(
        swept
            .iter()
            .all(|r| !["module", "Running script", "system", "secret"]
                .contains(&r.resource_type.as_str())),
        "migration 9 must remove every row whose id shape changed: {swept:?}"
    );
    assert!(
        !swept
            .iter()
            .any(|r| r.resource_type == "package"
                && ["bootstrap", "skip"].contains(&&*r.resource_id)),
        "the collapsed package bootstrap/skip ids must be swept: {swept:?}"
    );
    let known = std::collections::HashSet::new();
    let orphans = state.orphaned_package_resources(&known, &[]).unwrap();
    assert_eq!(
        orphans.len(),
        1,
        "the sweep must spare real package rows: {orphans:?}"
    );
    assert_eq!(orphans[0].package, "widget");
    assert_eq!(orphans[0].uninstall_cmd.as_deref(), Some("widgetmgr rm"));

    // A fresh apply re-derives the rows under the corrected id — and two
    // modules no longer contend for the same UNIQUE(resource_type, resource_id).
    // The two skipped modules beside them record nothing at all: nothing under
    // a module gated off this host was probed, so the run manages nothing for
    // it.
    let registry = ProviderRegistry::new();
    let reconciler = Reconciler::new(&registry, &state);
    let resolved = crate::test_helpers::make_empty_resolved();
    let modules: Vec<crate::modules::ResolvedModule> = ["nvim", "zsh"]
        .into_iter()
        .map(|name| {
            let mut m = crate::test_helpers::make_resolved_module(name);
            m.packages = vec![];
            m.files = vec![];
            m.dir = dir.path().to_path_buf();
            m
        })
        .collect();
    let owner = crate::reconciler::Owner::profile("test");
    let plan = Plan {
        phases: vec![
            Phase::from_actions(
                PhaseName::Modules,
                &owner,
                ["gated-a", "gated-b"]
                    .into_iter()
                    .map(|name| {
                        Action::Module(ModuleAction {
                            module_name: name.to_string(),
                            kind: ModuleActionKind::Skip {
                                reason: "platform not matched".to_string(),
                            },
                            origin: None,
                        })
                    })
                    .collect(),
            ),
            Phase::from_actions(
                PhaseName::PostScripts,
                &owner,
                ["nvim", "zsh"]
                    .into_iter()
                    .map(|name| {
                        Action::Module(ModuleAction {
                            module_name: name.to_string(),
                            kind: ModuleActionKind::RunScript {
                                // A no-op every shell this runs under reads.
                                script: crate::config::ScriptEntry::Simple("cd .".to_string()),
                                phase: crate::reconciler::ScriptPhase::PostApply,
                            },
                            origin: None,
                        })
                    })
                    .collect(),
            ),
        ],
        warnings: vec![],
    };
    let printer = crate::test_helpers::test_printer();
    reconciler
        .apply(
            &plan,
            &resolved,
            dir.path(),
            &printer,
            None,
            &modules,
            ReconcileContext::Apply,
            false,
            None,
            &crate::AbortFlag::new(),
        )
        .unwrap();

    let module_ids: Vec<String> = state
        .managed_resources()
        .unwrap()
        .into_iter()
        .filter(|r| r.resource_type == "module")
        .map(|r| r.resource_id)
        .collect();
    assert_eq!(
        module_ids,
        vec!["nvim:script".to_string(), "zsh:script".to_string()],
        "each module must re-appear under its own name-qualified id, and a \
         skipped module under none"
    );
}

#[test]
fn migration_10_folds_windows_file_path_keys_and_spares_unix_backslash_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let backup = |content: &[u8]| crate::FileState {
        content: content.to_vec(),
        content_hash: crate::sha256_hex(content),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };

    {
        let store = StateStore::open(&path).unwrap();
        let apply_id = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();
        // Keys as a pre-fold Windows host wrote them.
        store
            .store_file_backup(apply_id, r"C:\Users\me\.gitconfig", &backup(b"win"))
            .unwrap();
        store
            .store_file_backup(apply_id, r"\\srv\share\hosts", &backup(b"unc"))
            .unwrap();
        // A legal unix filename that merely contains a backslash: folding it
        // would re-point the row at a different file, so it must survive exact.
        store
            .store_file_backup(apply_id, r"/home/me/od\d.conf", &backup(b"nix"))
            .unwrap();
        // A Windows key authored with mixed separators is still Windows-rooted,
        // so its trailing backslashes have to fold with the rest.
        store
            .store_file_backup(apply_id, r"C:/Users/me\nvim\init.vim", &backup(b"mix"))
            .unwrap();
        store
            .upsert_module_file("nvim", r"C:\Users\me\init.lua", "h1", "Copy", apply_id)
            .unwrap();
        store
            .upsert_module_file("nvim", "C:/Users/me/init.lua", "h2", "Copy", apply_id)
            .unwrap();
        store
            .upsert_module_file("zsh", r"/home/me/od\d.zshrc", "h3", "Copy", apply_id)
            .unwrap();
        rewind_schema_version(&store, 9);
    }

    let state = StateStore::open(&path).unwrap();

    assert!(
        state
            .displaced_backup_for_path("C:/Users/me/.gitconfig")
            .unwrap()
            .is_some(),
        "a native-separator backup key must be reachable under its folded form"
    );
    assert!(
        state
            .displaced_backup_for_path(r"C:\Users\me\.gitconfig")
            .unwrap()
            .is_none(),
        "the native-separator key must not survive alongside the folded one"
    );
    assert!(
        state
            .displaced_backup_for_path("//srv/share/hosts")
            .unwrap()
            .is_some(),
        "a UNC key must fold too"
    );
    assert!(
        state
            .displaced_backup_for_path(r"/home/me/od\d.conf")
            .unwrap()
            .is_some(),
        "a unix filename containing a backslash must be left exact"
    );
    assert!(
        state
            .displaced_backup_for_path("C:/Users/me/nvim/init.vim")
            .unwrap()
            .is_some(),
        "a Windows key authored with mixed separators must fold whole"
    );

    let nvim = state.module_deployed_files("nvim").unwrap();
    assert_eq!(
        nvim.len(),
        1,
        "folding must collapse the two shapes onto one manifest row: {nvim:?}"
    );
    assert_eq!(nvim[0].file_path, "C:/Users/me/init.lua");
    assert_eq!(
        nvim[0].content_hash, "h1",
        "OR REPLACE keeps the row being folded and drops the twin it collides with"
    );

    let zsh = state.module_deployed_files("zsh").unwrap();
    assert_eq!(zsh.len(), 1);
    assert_eq!(
        zsh[0].file_path, r"/home/me/od\d.zshrc",
        "a unix manifest key containing a backslash must be left exact"
    );
}

// --- file_backups_after_apply ---

#[test]
fn file_backups_after_apply_returns_earliest_per_path() {
    let store = StateStore::open_in_memory().unwrap();

    let apply1 = store
        .record_apply("default", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("default", "hash2", ApplyStatus::Success, None)
        .unwrap();
    let apply3 = store
        .record_apply("default", "hash3", ApplyStatus::Success, None)
        .unwrap();

    // Backup same file at apply2 and apply3
    let state_v1 = crate::FileState {
        content: b"version1".to_vec(),
        content_hash: "hash-v1".into(),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    let state_v2 = crate::FileState {
        content: b"version2".to_vec(),
        content_hash: "hash-v2".into(),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };

    store
        .store_file_backup(apply2, "/etc/config", &state_v1)
        .unwrap();
    store
        .store_file_backup(apply3, "/etc/config", &state_v2)
        .unwrap();

    // Backups after apply1 should return the EARLIEST backup per path (apply2's version)
    let backups = store.file_backups_after_apply(apply1).unwrap();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].file_path, "/etc/config");
    assert_eq!(backups[0].apply_id, apply2);
    assert_eq!(backups[0].content_hash, "hash-v1");

    // Backups after apply2 should return apply3's version
    let backups_after_2 = store.file_backups_after_apply(apply2).unwrap();
    assert_eq!(backups_after_2.len(), 1);
    assert_eq!(backups_after_2[0].apply_id, apply3);
    assert_eq!(backups_after_2[0].content_hash, "hash-v2");

    // Backups after apply3 should be empty
    let backups_after_3 = store.file_backups_after_apply(apply3).unwrap();
    assert!(backups_after_3.is_empty());
}

#[test]
fn store_absent_backup_round_trips_with_existed_false() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    store
        .store_absent_backup(apply_id, "/home/user/new-file")
        .unwrap();

    let backup = store
        .get_file_backup(apply_id, "/home/user/new-file")
        .unwrap()
        .unwrap();
    assert!(
        !backup.existed,
        "absent marker must record existed=false so rollback removes the file"
    );
    assert!(backup.content.is_empty());
    assert_eq!(backup.content_hash, crate::sha256_hex(b""));
    assert_eq!(backup.permissions, None);
    assert!(!backup.was_symlink);
    assert!(!backup.oversized);
}

#[test]
fn store_file_backup_records_existed_true() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    let state = crate::FileState {
        content: b"present".to_vec(),
        content_hash: "h".into(),
        permissions: Some(0o644),
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    store
        .store_file_backup(apply_id, "/home/user/present", &state)
        .unwrap();

    let backup = store
        .get_file_backup(apply_id, "/home/user/present")
        .unwrap()
        .unwrap();
    assert!(backup.existed, "real backups must record existed=true");
}

#[test]
fn get_apply_backups_surfaces_existed_field() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    let present = crate::FileState {
        content: b"x".to_vec(),
        content_hash: "h".into(),
        permissions: None,
        is_symlink: false,
        symlink_target: None,
        oversized: false,
    };
    store
        .store_file_backup(apply_id, "/present", &present)
        .unwrap();
    store.store_absent_backup(apply_id, "/absent").unwrap();

    let backups = store.get_apply_backups(apply_id).unwrap();
    let present_rec = backups.iter().find(|b| b.file_path == "/present").unwrap();
    let absent_rec = backups.iter().find(|b| b.file_path == "/absent").unwrap();
    assert!(present_rec.existed);
    assert!(!absent_rec.existed);
}

#[test]
fn file_backups_after_apply_surfaces_existed_field() {
    let store = StateStore::open_in_memory().unwrap();
    let apply1 = store
        .record_apply("test", "h1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("test", "h2", ApplyStatus::Success, None)
        .unwrap();

    store.store_absent_backup(apply2, "/created-later").unwrap();

    let backups = store.file_backups_after_apply(apply1).unwrap();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].file_path, "/created-later");
    assert!(
        !backups[0].existed,
        "absent marker must surface existed=false through the rollback fallback query"
    );
}

#[test]
fn migration_8_defaults_existed_to_one_for_legacy_rows() {
    // Legacy-shaped INSERTs that omit the `existed` column must default to 1
    // so every pre-migration backup keeps today's content-restore behavior.
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();

    store
        .conn
        .execute(
            "INSERT INTO file_backups (apply_id, file_path, content_hash, content, was_symlink, oversized, backed_up_at)
             VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)",
            rusqlite::params![apply_id, "/legacy", "h", b"data".to_vec(), crate::utc_now_iso8601()],
        )
        .unwrap();

    let backup = store.get_file_backup(apply_id, "/legacy").unwrap().unwrap();
    assert!(
        backup.existed,
        "migration 8 default must keep legacy rows at existed=1"
    );
}

// --- journal_entries_after_apply ---

#[test]
fn journal_entries_after_apply_returns_completed_desc() {
    let store = StateStore::open_in_memory().unwrap();

    let apply1 = store
        .record_apply("default", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("default", "hash2", ApplyStatus::Success, None)
        .unwrap();

    // Journal entries for apply2
    let j1 = store
        .journal_begin(apply2, 0, "Packages", "install", "brew:curl", None)
        .unwrap();
    store.journal_complete(j1, 0, None, None).unwrap();
    let j2 = store
        .journal_begin(apply2, 1, "Packages", "install", "brew:wget", None)
        .unwrap();
    store.journal_complete(j2, 1, None, None).unwrap();
    // A failed entry should NOT be returned
    let j3 = store
        .journal_begin(apply2, 2, "Packages", "install", "brew:vim", None)
        .unwrap();
    store.journal_fail(j3, 2, "package not found").unwrap();

    let entries = store.journal_entries_after_apply(apply1).unwrap();
    assert_eq!(
        entries.len(),
        2,
        "should return only completed entries, not failed"
    );
    // Results are ordered by apply_id DESC, completion_index DESC
    assert_eq!(entries[0].resource_id, "brew:wget");
    assert_eq!(entries[1].resource_id, "brew:curl");
    assert_eq!(entries[0].status, "completed");
    assert_eq!(entries[1].status, "completed");
}

#[test]
fn journal_entries_after_apply_reports_in_completion_order_not_plan_order() {
    // Two lanes: the action at plan position 0 finishes LAST, which is exactly
    // what `action_index DESC` misreports once dispatch stops following plan
    // order.
    let store = StateStore::open_in_memory().unwrap();
    let apply1 = store
        .record_apply("default", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("default", "hash2", ApplyStatus::Success, None)
        .unwrap();

    let slow = store
        .journal_begin(apply2, 0, "Packages", "install", "brew:slow", None)
        .unwrap();
    let quick = store
        .journal_begin(apply2, 1, "Packages", "install", "apt:quick", None)
        .unwrap();
    store.journal_complete(quick, 0, None, None).unwrap();
    store.journal_complete(slow, 1, None, None).unwrap();

    let entries = store.journal_entries_after_apply(apply1).unwrap();
    let ids: Vec<&str> = entries.iter().map(|e| e.resource_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["brew:slow", "apt:quick"],
        "most-recent-first means the last FINISH, not the last plan position"
    );
}

#[test]
fn journal_complete_always_pairs_completion_index_with_completed_status() {
    // `journal_entries_after_apply` filters to `status = 'completed'` and
    // orders by `completion_index` with no NULL fallback; that is only sound
    // because `journal_complete` is the sole writer of `status = 'completed'`
    // and it sets `completion_index` in the same `UPDATE`. A `pending` row
    // (a run killed before collection) never reaches this query at all — the
    // `WHERE` clause excludes it before ordering is evaluated.
    let store = StateStore::open_in_memory().unwrap();
    let apply1 = store
        .record_apply("default", "hash1", ApplyStatus::Success, None)
        .unwrap();
    let apply2 = store
        .record_apply("default", "hash2", ApplyStatus::Success, None)
        .unwrap();

    let completed = store
        .journal_begin(apply2, 0, "Packages", "install", "brew:done", None)
        .unwrap();
    store.journal_complete(completed, 0, None, None).unwrap();
    // Left pending — never collected, so it must stay excluded.
    store
        .journal_begin(apply2, 1, "Packages", "install", "brew:stuck", None)
        .unwrap();

    let entries = store.journal_entries_after_apply(apply1).unwrap();
    assert_eq!(
        entries.len(),
        1,
        "a pending row must not surface via journal_entries_after_apply"
    );
    assert_eq!(entries[0].resource_id, "brew:done");
    assert_eq!(
        entries[0].completion_index,
        Some(0),
        "journal_complete always writes completion_index alongside status"
    );
}

#[test]
fn completion_index_backfills_every_historical_row_from_its_plan_position() {
    // Every historical apply WAS sequential, so completion order was plan
    // order — which is what makes the backfill exact rather than a guess.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        let apply_id = store
            .record_apply("default", "hash", ApplyStatus::Success, None)
            .unwrap();
        for (index, resource) in [(0usize, "brew:curl"), (1, "brew:wget"), (2, "brew:vim")] {
            let id = store
                .journal_begin(apply_id, index, "Packages", "install", resource, None)
                .unwrap();
            store.journal_complete(id, index, None, None).unwrap();
        }
        rewind_schema_version(&store, 14);
    }

    let store = StateStore::open(&path).unwrap();
    let entries = store.journal_entries(1).unwrap();
    assert_eq!(entries.len(), 3);
    for entry in &entries {
        assert_eq!(
            entry.completion_index,
            Some(entry.action_index),
            "the backfill reproduces the sequential run's completion order"
        );
    }
}

#[test]
fn legacy_chmod_tracking_rows_carrying_their_mode_are_swept_on_open() {
    // `file:chmod:<mode>:<target>` dropped only its verb, so every
    // permissions fix recorded the mode glued to the path. The parse now
    // yields the bare target, and nothing sweeps `managed_resources` on
    // observation — so without the migration a host that ever ran a chmod
    // shows both spellings in `cfgd status` forever.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        for rid in [
            "0o600:/etc/config.yaml",
            "0o755:C:/Users/u/bin",
            "/etc/config.yaml",
        ] {
            store
                .upsert_managed_resource("file", rid, "file", None, "local", None, None)
                .unwrap();
        }
        // A path that merely LOOKS mode-prefixed is another type's row and a
        // legal filename either way; the sweep is scoped to `file`.
        store
            .upsert_managed_resource("env", "0o600:/etc/env", "env-rc", None, "local", None, None)
            .unwrap();
        rewind_schema_version(&store, 22);
    }

    let store = StateStore::open(&path).unwrap();
    let mut rows: Vec<(String, String)> = store
        .managed_resources()
        .unwrap()
        .into_iter()
        .map(|r| (r.resource_type, r.resource_id))
        .collect();
    rows.sort_unstable();
    assert_eq!(
        rows,
        vec![
            ("env".to_string(), "0o600:/etc/env".to_string()),
            ("file".to_string(), "/etc/config.yaml".to_string()),
        ],
        "every mode-prefixed file row goes, the corrected twin and the other \
         type's row stay"
    );
}

#[test]
fn legacy_manager_provision_rows_meet_the_package_grammar_on_open() {
    // The daemon once recorded a failed provision cascade as
    // `('manager', 'provision:<name>')` and its planned refusals as
    // `('manager', 'refuse:<name>')`, while every live check mints both under
    // `package` — and nothing on a CLI-only host resolves the `manager`
    // spellings. Opening the store settles the legacy rows as ONE sweep over
    // both retyped ids: one with a standing `package` twin is the duplicate
    // and resolves, one without a twin is the only record of the finding and
    // retypes, and history keeps the type it was recorded under. The rewind
    // lands at 21 — the version real stores hold after migration 20's
    // provision-only form ran — so the reopen drives exactly the
    // already-migrated path migration 21 exists for, provision rows settling
    // through its repeated predicate.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        // A legacy row already resolved before the upgrade: history.
        store
            .record_drift("manager", "provision:old", None, None, "local")
            .unwrap();
        store.resolve_all_drift().unwrap();
        // Each retyped spelling gets a legacy row with a standing package
        // twin, and one without.
        for (rtype, rid) in [
            ("manager", "provision:snap"),
            ("package", "provision:snap"),
            ("manager", "provision:pipx"),
            ("manager", "refuse:brew"),
            ("package", "refuse:brew"),
            ("manager", "refuse:npm"),
        ] {
            store.record_drift(rtype, rid, None, None, "local").unwrap();
        }
        rewind_schema_version(&store, 21);
    }

    let store = StateStore::open(&path).unwrap();
    let mut standing: Vec<(String, String)> = store
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|e| (e.resource_type, e.resource_id))
        .collect();
    standing.sort_unstable();
    assert_eq!(
        standing,
        vec![
            ("package".to_string(), "provision:pipx".to_string()),
            ("package".to_string(), "provision:snap".to_string()),
            ("package".to_string(), "refuse:brew".to_string()),
            ("package".to_string(), "refuse:npm".to_string()),
        ],
        "each twinned legacy row resolves, each lone one retypes"
    );
    let resolved_as = |rtype: &str, rid: &str| -> i64 {
        store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM drift_events
                     WHERE resource_type = ?1 AND resource_id = ?2
                     AND resolved_at IS NOT NULL",
                params![rtype, rid],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        resolved_as("manager", "provision:snap"),
        1,
        "the duplicate is resolved in place, keeping its recorded type"
    );
    assert_eq!(
        resolved_as("manager", "refuse:brew"),
        1,
        "the refuse twin gets the same in-place resolve"
    );
    assert_eq!(
        resolved_as("manager", "provision:old"),
        1,
        "a row resolved before the upgrade is history and keeps its type"
    );
    let indexed: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_drift_events_resource'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        indexed, 1,
        "the resource-key index lands with the migration"
    );
}

#[test]
fn legacy_colon_spelled_system_rows_meet_the_composer_grammar_on_open() {
    // The daemon tick recorded `('system', '<configurator>:<key>')` while
    // every resolver matches the composer's `<configurator>.<key>`, so an
    // apply that converged the setting never touched the row. Opening the
    // store respells the lone rows and resolves the ones whose dot twin
    // already stands. The split is on the FIRST colon and only where the
    // segment before it holds no dot: a KEY may carry a colon, and an id that
    // is already dot-spelled must come through untouched.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        for (rtype, rid) in [
            ("system", "gsettings:org.gnome.interface"),
            ("system", "sysctl.vm.swappiness"),
            ("system", "windowsRegistry.HKCU:\\Software\\cfgd"),
            ("system", "shell:aliases"),
            ("system", "shell.aliases"),
            // Another type's row of the same shape: the sweep is scoped to
            // `system`, and `<mgr>:<pkg>` is a package row's own grammar.
            ("package", "brew:ripgrep"),
        ] {
            store.record_drift(rtype, rid, None, None, "local").unwrap();
        }
        rewind_schema_version(&store, 23);
    }

    let store = StateStore::open(&path).unwrap();
    let mut standing: Vec<(String, String)> = store
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|e| (e.resource_type, e.resource_id))
        .collect();
    standing.sort_unstable();
    assert_eq!(
        standing,
        vec![
            ("package".to_string(), "brew:ripgrep".to_string()),
            (
                "system".to_string(),
                "gsettings.org.gnome.interface".to_string()
            ),
            ("system".to_string(), "shell.aliases".to_string()),
            ("system".to_string(), "sysctl.vm.swappiness".to_string()),
            (
                "system".to_string(),
                "windowsRegistry.HKCU:\\Software\\cfgd".to_string()
            ),
        ],
        "the lone colon row is respelled, the twinned one resolves, and every \
         other row is untouched"
    );
    let resolved_rows: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM drift_events WHERE resolved_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        resolved_rows, 1,
        "exactly the duplicate colon row resolves; nothing else is touched"
    );
}

#[test]
fn a_module_skip_row_from_a_pre_fix_daemon_is_resolved_and_its_tracking_row_dropped() {
    // The pre-fix tick recorded `('module', '<name>:skip')` on every pass over
    // a module it skipped whole, plus a matching tracking row. Nothing mints,
    // heals or re-finds that shape now, so without the migration it stands
    // forever. A per-file row is the live finding shape and must come through
    // untouched, and so must a row whose own grammar merely ENDS in those five
    // characters: the migration's predicate is `module_row_facet`'s, which
    // judges the FIRST separator, so `mod:extra:skip` and `mod/path:skip` are
    // not skip rows. The hook rows of the same shape are migration 27's.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        for rid in [
            "gated:skip",
            "nvim/.vimrc",
            "mod:extra:skip",
            "mod/path:skip",
        ] {
            store
                .record_drift("module", rid, None, None, "local")
                .unwrap();
            store
                .upsert_managed_resource(
                    "module",
                    rid,
                    crate::reconciler::recorded_resource_kind("module", rid),
                    None,
                    "local",
                    None,
                    None,
                )
                .unwrap();
        }
        // Another type carrying the same tail: the sweep is scoped to `module`.
        store
            .record_drift("package", "brew:skip", None, None, "local")
            .unwrap();
        rewind_schema_version(&store, 24);
    }

    let store = StateStore::open(&path).unwrap();
    let mut standing: Vec<(String, String)> = store
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|e| (e.resource_type, e.resource_id))
        .collect();
    standing.sort_unstable();
    assert_eq!(
        standing,
        vec![
            ("module".to_string(), "mod/path:skip".to_string()),
            ("module".to_string(), "mod:extra:skip".to_string()),
            ("module".to_string(), "nvim/.vimrc".to_string()),
            ("package".to_string(), "brew:skip".to_string()),
        ],
        "only the whole-module skip row resolves"
    );
    let tracked: Vec<String> = store
        .managed_resources()
        .unwrap()
        .into_iter()
        .map(|r| r.resource_id)
        .collect();
    let mut tracked = tracked;
    tracked.sort_unstable();
    assert_eq!(
        tracked,
        vec![
            "mod/path:skip".to_string(),
            "mod:extra:skip".to_string(),
            "nvim/.vimrc".to_string()
        ],
        "the skip row's tracking row is dropped and every sibling kept"
    );
}

#[test]
fn every_script_row_from_a_pre_fix_daemon_is_resolved_and_its_tracking_row_kept() {
    // The pre-fix tick recorded a drift row for every script it planned, in
    // both shapes: `('module', '<name>:script')` for a module's lifecycle hook
    // and `('script', '<body>')` for a profile's own lifecycle step (older
    // still, `('Running script', '<body>')`). A planned script is an act a run
    // performs, so nothing mints either row now, no apply heals one and no CLI
    // check re-finds one — `<name>:script` names no file and no check ever
    // reads a script body — and without the migration an owner that declares
    // only scripts reads Drifted forever. The tracking rows STAY: they record
    // that this host ran the scripts, which is a fact about the machine.
    //
    // The module predicate is `module_row_facet`'s, so a row whose own grammar
    // merely ends in those seven characters (`mod:extra:script`,
    // `mod/path:script`) is not a hook row, and that clause is scoped to the
    // `module` type — a `package` row reading `brew:script` stands.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        for rid in [
            "nvim:script",
            "mod:extra:script",
            "mod/path:script",
            "nvim/.vimrc",
        ] {
            store
                .record_drift("module", rid, None, None, "local")
                .unwrap();
            store
                .upsert_managed_resource(
                    "module",
                    rid,
                    crate::reconciler::recorded_resource_kind("module", rid),
                    None,
                    "local",
                    None,
                    None,
                )
                .unwrap();
        }
        for rtype in ["script", "Running script"] {
            store
                .record_drift(rtype, "echo hi", None, None, "local")
                .unwrap();
            store
                .upsert_managed_resource(
                    rtype,
                    "echo hi",
                    crate::reconciler::recorded_resource_kind(rtype, "echo hi"),
                    None,
                    "local",
                    None,
                    None,
                )
                .unwrap();
        }
        store
            .record_drift("package", "brew:script", None, None, "local")
            .unwrap();
        rewind_schema_version(&store, 27);
    }

    let store = StateStore::open(&path).unwrap();
    let mut standing: Vec<(String, String)> = store
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|e| (e.resource_type, e.resource_id))
        .collect();
    standing.sort_unstable();
    assert_eq!(
        standing,
        vec![
            ("module".to_string(), "mod/path:script".to_string()),
            ("module".to_string(), "mod:extra:script".to_string()),
            ("module".to_string(), "nvim/.vimrc".to_string()),
            ("package".to_string(), "brew:script".to_string()),
        ],
        "both script shapes resolve and nothing else does"
    );
    let mut tracked: Vec<String> = store
        .managed_resources()
        .unwrap()
        .into_iter()
        .map(|r| r.resource_id)
        .collect();
    tracked.sort_unstable();
    assert_eq!(
        tracked,
        vec![
            "echo hi".to_string(),
            "echo hi".to_string(),
            "mod/path:script".to_string(),
            "mod:extra:script".to_string(),
            "nvim/.vimrc".to_string(),
            "nvim:script".to_string()
        ],
        "every tracking row survives, both scripts' included"
    );
}

// --- concurrent in-memory stores ---

#[test]
fn concurrent_in_memory_stores_are_independent() {
    let store_a = StateStore::open_in_memory().unwrap();
    let store_b = StateStore::open_in_memory().unwrap();

    store_a
        .record_apply("default", "hash-a", ApplyStatus::Success, None)
        .unwrap();

    // store_b should be empty — separate database
    assert!(store_b.last_apply().unwrap().is_none());
    assert_eq!(store_a.history(10).unwrap().len(), 1);
    assert_eq!(store_b.history(10).unwrap().len(), 0);
}

// --- schema migration ---

#[test]
fn migration_25_adds_the_scoped_scan_table_without_touching_the_machine_wide_stamp() {
    // A store at 25 is one that has never held a scoped scan stamp. Opening
    // it must create the table and leave `last_scan` exactly as it was: the
    // two dates answer different questions — one check of the whole machine,
    // one check of a single module's scope — and a migration that reset the
    // machine-wide stamp would report a scanned host as never checked.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        store.record_scan().unwrap();
        store
            .conn
            .execute_batch("DROP TABLE scoped_scans;")
            .unwrap();
        rewind_schema_version(&store, 25);
    }

    let store = StateStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), MIGRATIONS.len());
    assert_eq!(
        store.scoped_scan_stamps().unwrap(),
        std::collections::BTreeMap::new(),
        "the table lands empty and readable"
    );
    assert!(
        store.last_scan_at().unwrap().is_some(),
        "the machine-wide stamp survives the upgrade"
    );
    let stamped = store.record_scoped_scan(["module:nvim"]).unwrap();
    assert_eq!(
        store.scoped_scan_stamps().unwrap().get("module:nvim"),
        Some(&stamped),
        "the new table takes a stamp keyed by the owner token"
    );
}

#[test]
fn schema_version_after_open() {
    let store = StateStore::open_in_memory().unwrap();
    let version = store.schema_version().unwrap();
    assert!(
        version >= 4,
        "schema version should be at least 4 after migrations: got {version}"
    );
}

#[test]
fn schema_version_read_error_propagates_instead_of_replaying_migrations() {
    // A `schema_version` table that EXISTS but has lost its row is not a
    // fresh database (a fresh database is one that never created the table
    // at all) — it is exactly the transient/corrupt-read shape the fix
    // guards. `StateStore::open` must surface an error rather than folding
    // it to `0` and replaying every migration, several of which are
    // non-idempotent `ALTER TABLE ... ADD COLUMN` and abort on replay with
    // "duplicate column name".
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        store
            .conn
            .execute("DELETE FROM schema_version", [])
            .unwrap();
    }

    let message = match StateStore::open(&path) {
        Ok(_) => {
            panic!("a schema_version table with no row must error, not silently read as version 0")
        }
        Err(e) => e.to_string(),
    };
    assert!(
        !message.contains("duplicate column name"),
        "a genuine read failure must be reported as itself, not surface as a replayed migration's own failure: {message}"
    );
}

#[test]
fn migration_13_reaches_a_database_already_past_the_backup_runs_insertion_point() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    // Simulate a database last migrated by a build that predates
    // `backup_runs`: every earlier table exists and schema_version already
    // stands at 12. The migration runner is positional, so `backup_runs` must
    // sit at the array tail — inserted mid-array it would never run for this
    // database. Dropping the table instead of rebuilding the old schema by
    // hand keeps the fixture from rotting as earlier migrations change.
    {
        let store = StateStore::open(&path).unwrap();
        // Rewind first: the rewind un-adds every column a later migration added,
        // and one of them is on `backup_runs`, which the next line removes.
        rewind_schema_version(&store, 12);
        store.conn.execute("DROP TABLE backup_runs", []).unwrap();
    }

    let state = StateStore::open(&path).unwrap();
    assert!(
        state.backup_runs("any").unwrap().is_empty(),
        "backup_runs must exist and be readable after replaying the tail migration"
    );
    assert_eq!(state.schema_version().unwrap(), MIGRATIONS.len());
}

fn doubled_prefix_snapshot(key: &str) -> crate::compliance::ComplianceSnapshot {
    use crate::compliance::{
        ComplianceCheck, ComplianceSnapshot, ComplianceStatus, ComplianceSummary, MachineInfo,
    };
    ComplianceSnapshot {
        timestamp: crate::utc_now_iso8601(),
        machine: MachineInfo {
            hostname: "host".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
        },
        profile: "default".to_string(),
        sources: vec![],
        checks: vec![ComplianceCheck {
            category: "system".to_string(),
            key: Some(key.to_string()),
            status: ComplianceStatus::Violation,
            ..Default::default()
        }],
        summary: ComplianceSummary {
            compliant: 0,
            warning: 0,
            violation: 1,
        },
    }
}

#[test]
fn migration_14_undoubles_the_configurator_name_in_persisted_system_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");

    {
        let store = StateStore::open(&path).unwrap();
        let apply_id = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();

        // Ids as the self-prefixing configurators wrote them.
        store
            .upsert_managed_resource(
                "system",
                "sshKeys.sshKeys.default.exists",
                "system",
                None,
                "local",
                None,
                Some(apply_id),
            )
            .unwrap();
        store
            .record_drift(
                "system",
                "seccomp.seccomp.default-audit",
                Some("present"),
                Some("missing"),
                "local",
            )
            .unwrap();
        store
            .journal_begin(
                apply_id,
                0,
                "System",
                "system",
                "kubelet.kubelet.maxPods",
                None,
            )
            .unwrap();
        store
            .store_compliance_snapshot(&doubled_prefix_snapshot(
                "apparmor.apparmor.test-profile.file",
            ))
            .unwrap();
        // A row whose stored hash does not describe its stored JSON — the shape
        // every snapshot the daemon wrote before the hash derivation was unified
        // carries, and one the public API can no longer produce.
        let (stale_json, _) = crate::compliance::snapshot_content_hash(&doubled_prefix_snapshot(
            "cert.kubelet-client.cert.mode",
        ))
        .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO compliance_snapshots (timestamp, content_hash, snapshot_json,
                    summary_compliant, summary_warning, summary_violation)
                 VALUES ('2026-01-01T00:00:00Z', 'stale-hash', ?1, 0, 0, 1)",
                rusqlite::params![stale_json],
            )
            .unwrap();
        // A snapshot that will not parse: the rehash must leave its hash alone
        // rather than fail, which inside the runner's EXCLUSIVE transaction
        // would roll the whole migration back and leave the store unopenable.
        store
            .conn
            .execute(
                "INSERT INTO compliance_snapshots (timestamp, content_hash, snapshot_json,
                    summary_compliant, summary_warning, summary_violation)
                 VALUES ('2026-01-01T00:00:01Z', 'corrupt-row-hash', '{not json', 0, 0, 0)",
                [],
            )
            .unwrap();

        // Controls. A configurator whose key prefix merely RESEMBLES its name
        // (`certificates` → `cert.…`) is not doubled; a longer name sharing the
        // doubled prefix's opening (`containerd.containerdx`) has no second
        // segment boundary; a lowercased twin proves the match is case-SENSITIVE
        // (SQLite's LIKE is not, GLOB is); and a non-`system` row proves the
        // rewrite is scoped by resource type rather than by id shape alone.
        store
            .upsert_managed_resource(
                "system",
                "certificates.cert.kubelet-client.cert",
                "system",
                None,
                "local",
                None,
                Some(apply_id),
            )
            .unwrap();
        store
            .upsert_managed_resource(
                "system",
                "containerd.containerdx",
                "system",
                None,
                "local",
                None,
                Some(apply_id),
            )
            .unwrap();
        store
            .upsert_managed_resource(
                "system",
                "sshkeys.sshkeys.default.exists",
                "system",
                None,
                "local",
                None,
                Some(apply_id),
            )
            .unwrap();
        store
            .record_drift(
                "file",
                "seccomp.seccomp.default-audit",
                None,
                Some("modified"),
                "local",
            )
            .unwrap();

        // Hardcoded, not `MIGRATIONS.len() - 1`: this test means "replay the
        // id-undoubling rewrite", so appending a later migration must not
        // silently re-point it at the new tail.
        rewind_schema_version(&store, 13);
    }

    let state = StateStore::open(&path).unwrap();

    let ids: Vec<String> = state
        .managed_resources()
        .unwrap()
        .into_iter()
        .filter(|r| r.resource_type == "system")
        .map(|r| r.resource_id)
        .collect();
    assert!(
        ids.contains(&"sshKeys.default.exists".to_string()),
        "the doubled managed_resources id must be rewritten: {ids:?}"
    );
    assert!(
        ids.contains(&"certificates.cert.kubelet-client.cert".to_string())
            && ids.contains(&"containerd.containerdx".to_string())
            && ids.contains(&"sshkeys.sshkeys.default.exists".to_string()),
        "no control id may be rewritten: {ids:?}"
    );

    let drift: Vec<(String, String)> = state
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|d| (d.resource_type, d.resource_id))
        .collect();
    assert!(
        drift.contains(&("system".to_string(), "seccomp.default-audit".to_string())),
        "the doubled drift id must be rewritten: {drift:?}"
    );
    assert!(
        drift.contains(&(
            "file".to_string(),
            "seccomp.seccomp.default-audit".to_string()
        )),
        "a non-system drift row must be left alone: {drift:?}"
    );

    let journal_ids: Vec<String> = state
        .journal_entries(1)
        .unwrap()
        .into_iter()
        .map(|e| e.resource_id)
        .collect();
    assert_eq!(journal_ids, vec!["kubelet.maxPods".to_string()]);

    let rewritten = state
        .compliance_history(None, 10)
        .unwrap()
        .into_iter()
        // The deliberately-corrupt row does not deserialize; every other row must.
        .filter_map(|row| state.get_compliance_snapshot(row.id).ok().flatten())
        .map(|snapshot| snapshot.checks[0].key.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rewritten.len(), 2);
    assert!(
        rewritten.contains(&"apparmor.test-profile.file".to_string()),
        "the doubled compliance check key must be rewritten: {rewritten:?}"
    );
    assert!(
        rewritten.contains(&"cert.kubelet-client.cert.mode".to_string()),
        "an undoubled check key must survive verbatim: {rewritten:?}"
    );

    // Every row's hash must describe the row: the rewritten snapshot because its
    // JSON moved, and the stale-hash row because nothing else ever repairs it.
    let hashes: Vec<(String, String)> = state
        .conn
        .prepare("SELECT content_hash, snapshot_json FROM compliance_snapshots")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(hashes.len(), 3);
    for (hash, json) in &hashes {
        match crate::compliance::snapshot_json_content_hash(json) {
            Ok(derived) => assert_eq!(
                hash, &derived,
                "content_hash must be re-derived from the stored JSON"
            ),
            Err(_) => assert_eq!(
                hash, "corrupt-row-hash",
                "an unparseable snapshot must keep the hash it had"
            ),
        }
    }

    assert_eq!(state.schema_version().unwrap(), MIGRATIONS.len());
}

#[test]
fn migration_46_strips_credentials_from_recorded_system_settings() {
    const RAW_KEY: &str = "git.url.https://u:s3cr3t@h.test/.insteadOf";
    const KEY: &str = "git.url.https://h.test/.insteadOf";
    const SECOND: &str = "git.url.https://h.test/.insteadOf (2)";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        let apply_id = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();
        let later = store
            .record_apply("default", "h", ApplyStatus::Success, None)
            .unwrap();
        // Two settings that differ in their credentials alone: both stay, and the
        // one applied last has the plain id whichever is read first.
        store
            .upsert_managed_resource("system", RAW_KEY, "local", None, "local", None, Some(later))
            .unwrap();
        for (kind, id) in [
            ("system", "git.url.https://a:old@h.test/.insteadOf"),
            ("system", "sysctl.vm.swappiness"),
            ("file", "/srv//u:p@x/notes"),
        ] {
            store
                .upsert_managed_resource(kind, id, "local", None, "local", None, Some(apply_id))
                .unwrap();
        }
        store
            .record_drift(
                "system",
                RAW_KEY,
                Some("https://u:s3cr3t@h.test/"),
                None,
                "local",
            )
            .unwrap();
        store
            .record_drift(
                "system",
                "git.http.proxy",
                Some("http://u:s3cr3t@p.test"),
                Some("http://p.test"),
                "local",
            )
            .unwrap();
        store
            .journal_begin(apply_id, 0, "System", "system", RAW_KEY, None)
            .unwrap();
        store
            .store_compliance_snapshot(&doubled_prefix_snapshot(RAW_KEY))
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO compliance_snapshots (timestamp, content_hash, snapshot_json,
                    summary_compliant, summary_warning, summary_violation)
                 VALUES ('2026-01-01T00:00:01Z', 'corrupt-row-hash', '{not json // @', 0, 0, 0)",
                [],
            )
            .unwrap();
        rewind_schema_version(&store, 45);
    }

    let state = StateStore::open(&path).unwrap();
    let managed = state.managed_resources().unwrap();
    let applied = |id: &str| {
        let row = managed.iter().find(|row| row.resource_id == id).unwrap();
        row.last_applied
    };
    assert!(applied(KEY) > applied(SECOND), "{managed:?}");
    let mut ids: Vec<String> = managed.into_iter().map(|r| r.resource_id).collect();
    ids.sort();
    assert_eq!(
        ids,
        ["/srv//u:p@x/notes", KEY, SECOND, "sysctl.vm.swappiness"]
    );

    let mut drift: Vec<_> = state
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|d| (d.resource_id, d.expected, d.actual))
        .collect();
    drift.sort();
    assert_eq!(
        drift,
        [
            (
                "git.http.proxy".to_string(),
                Some("http://p.test".to_string()),
                Some("http://p.test".to_string())
            ),
            (KEY.to_string(), Some("https://h.test/".to_string()), None),
        ]
    );
    assert_eq!(state.journal_entries(1).unwrap()[0].resource_id, KEY);

    let rows: Vec<(String, String)> = state
        .conn
        .prepare("SELECT content_hash, snapshot_json FROM compliance_snapshots ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        rows[0].1.contains(KEY) && !rows[0].1.contains("s3cr3t"),
        "{rows:?}"
    );
    assert_eq!(
        rows[0].0,
        crate::compliance::snapshot_json_content_hash(&rows[0].1).unwrap()
    );
    // The hash a fresh scan of the same machine takes, so the upgrade alone
    // reads as no change.
    assert_eq!(
        rows[0].0,
        crate::compliance::snapshot_content_hash(&doubled_prefix_snapshot(KEY))
            .unwrap()
            .1
    );
    assert_eq!(
        rows[1],
        ("corrupt-row-hash".to_string(), "{not json // @".to_string())
    );
}

#[test]
fn migration_14_is_a_no_op_on_a_fresh_store() {
    let store = StateStore::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), MIGRATIONS.len());
    assert!(store.managed_resources().unwrap().is_empty());
    assert!(store.unresolved_drift().unwrap().is_empty());
    assert!(store.compliance_history(None, 10).unwrap().is_empty());
}

// --- get_apply by id ---

#[test]
fn get_apply_existing_and_nonexistent() {
    let store = StateStore::open_in_memory().unwrap();

    let apply_id = store
        .record_apply(
            "default",
            "plan-hash",
            ApplyStatus::Success,
            Some("{\"summary\": true}"),
        )
        .unwrap();

    let found = store.get_apply(apply_id).unwrap();
    assert!(found.is_some());
    let rec = found.unwrap();
    assert_eq!(rec.id, apply_id);
    assert_eq!(rec.plan_hash, "plan-hash");
    assert_eq!(rec.status, ApplyStatus::Success);
    assert_eq!(rec.summary.as_deref(), Some("{\"summary\": true}"));

    let not_found = store.get_apply(99999).unwrap();
    assert!(not_found.is_none());
}

// --- update_apply_status ---

#[test]
fn update_apply_status_changes_status() {
    let store = StateStore::open_in_memory().unwrap();

    let apply_id = store
        .record_apply("default", "hash", ApplyStatus::InProgress, None)
        .unwrap();

    store
        .update_apply_status(apply_id, ApplyStatus::Success, Some("{\"total\": 5}"))
        .unwrap();

    let rec = store.get_apply(apply_id).unwrap().unwrap();
    assert_eq!(rec.status, ApplyStatus::Success);
    assert_eq!(rec.summary.as_deref(), Some("{\"total\": 5}"));
}

// --- migrate_state_db ---

#[test]
fn migrate_state_db_moves_db_and_reopens() {
    let legacy = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let new_dir = new.path().join("state");

    // Seed a schema-bearing DB at the legacy location.
    {
        let store = StateStore::open_in_dir(legacy.path()).unwrap();
        store
            .record_apply("default", "h1", ApplyStatus::Success, Some("seed"))
            .unwrap();
    }

    let migrated = migrate_state_db(legacy.path(), &new_dir).unwrap();
    assert!(migrated, "a DB present at legacy must report migrated=true");
    assert!(
        new_dir.join(STATE_DB_FILENAME).exists(),
        "DB must exist at new dir"
    );
    assert!(
        !legacy.path().join(STATE_DB_FILENAME).exists(),
        "legacy DB must be gone"
    );

    // Reopens cleanly at the new location.
    let store = StateStore::open_in_dir(&new_dir).unwrap();
    assert!(store.last_apply().unwrap().is_some());
}

#[test]
fn migrate_state_db_preserves_committed_rows() {
    let legacy = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let new_dir = new.path().join("state");

    // Write through the real store (WAL mode) and close it so the row is
    // committed but possibly still in the WAL.
    {
        let store = StateStore::open_in_dir(legacy.path()).unwrap();
        store
            .record_apply("prod", "deadbeef", ApplyStatus::Success, Some("survives"))
            .unwrap();
    }

    assert!(migrate_state_db(legacy.path(), &new_dir).unwrap());

    let store = StateStore::open_in_dir(&new_dir).unwrap();
    let rec = store
        .last_apply()
        .unwrap()
        .expect("the committed row must survive the move");
    assert_eq!(rec.profile, "prod");
    assert_eq!(rec.plan_hash, "deadbeef");
    assert_eq!(rec.summary.as_deref(), Some("survives"));
}

#[test]
fn migrate_state_db_never_clobbers_existing_new_db() {
    let legacy = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let new_dir = new.path().join("state");
    std::fs::create_dir_all(&new_dir).unwrap();

    // Distinct content already at the destination.
    let new_db = new_dir.join(STATE_DB_FILENAME);
    std::fs::write(&new_db, b"DO-NOT-OVERWRITE").unwrap();

    // A real DB at legacy.
    {
        let store = StateStore::open_in_dir(legacy.path()).unwrap();
        store
            .record_apply("x", "y", ApplyStatus::Success, None)
            .unwrap();
    }

    let migrated = migrate_state_db(legacy.path(), &new_dir).unwrap();
    assert!(!migrated, "an existing new DB must short-circuit to false");
    assert_eq!(std::fs::read(&new_db).unwrap(), b"DO-NOT-OVERWRITE");
    assert!(
        legacy.path().join(STATE_DB_FILENAME).exists(),
        "legacy DB stays put"
    );
}

#[test]
fn migrate_state_db_no_legacy_db_is_noop() {
    let legacy = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let migrated = migrate_state_db(legacy.path(), &new.path().join("state")).unwrap();
    assert!(!migrated, "no legacy DB means nothing to migrate");
}

/// A `state.db` this user cannot follow is there all the same: taken for a
/// missing one, the old store is left behind or moved over what is in its way.
#[cfg(unix)]
#[test]
fn migrate_state_db_refuses_a_store_it_cannot_follow_and_moves_nothing() {
    for looped_is_new in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (legacy, new) = (root.path().join("legacy"), root.path().join("new"));
        std::fs::create_dir(&legacy).unwrap();
        std::fs::create_dir(&new).unwrap();
        let (looped, real) = if looped_is_new {
            (new.join(STATE_DB_FILENAME), legacy.join(STATE_DB_FILENAME))
        } else {
            (legacy.join(STATE_DB_FILENAME), legacy.join("kept.db"))
        };
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        drop(StateStore::open(&real).unwrap());
        let before = std::fs::read(&real).unwrap();

        let moved = migrate_state_db(&legacy, &new);

        assert!(moved.is_err(), "new: {looped_is_new}: {moved:?}");
        assert_eq!(std::fs::read(&real).unwrap(), before);
        assert_eq!(std::fs::read_link(&looped).unwrap(), looped);
    }
}

#[test]
fn migrate_state_db_preserves_sidecars_when_checkpoint_fails() {
    let legacy = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let new_dir = new.path().join("state");

    // A legacy "db" whose bytes are NOT a valid SQLite file: Connection::open
    // succeeds (open is lazy) but the wal_checkpoint PRAGMA fails, deterministically
    // forcing the checkpoint-failure branch on Linux without any lock-timing races.
    let legacy_db = legacy.path().join(STATE_DB_FILENAME);
    std::fs::write(&legacy_db, b"this is not a sqlite database").unwrap();
    std::fs::write(
        legacy.path().join(format!("{STATE_DB_FILENAME}-wal")),
        b"wal-bytes",
    )
    .unwrap();
    std::fs::write(
        legacy.path().join(format!("{STATE_DB_FILENAME}-shm")),
        b"shm-bytes",
    )
    .unwrap();

    let migrated = migrate_state_db(legacy.path(), &new_dir).unwrap();
    assert!(migrated, "a present legacy DB still reports migrated=true");
    assert!(
        new_dir.join(STATE_DB_FILENAME).exists(),
        "main DB must land at new dir"
    );
    // The checkpoint failed, so committed-but-unfolded sidecars must be carried
    // across (with their bytes intact) rather than dropped.
    assert_eq!(
        std::fs::read(new_dir.join(format!("{STATE_DB_FILENAME}-wal"))).unwrap(),
        b"wal-bytes",
        "WAL sidecar bytes must be preserved at new dir on checkpoint failure"
    );
    assert_eq!(
        std::fs::read(new_dir.join(format!("{STATE_DB_FILENAME}-shm"))).unwrap(),
        b"shm-bytes",
        "SHM sidecar bytes must be preserved at new dir on checkpoint failure"
    );
    // And removed from legacy (moved, not copied).
    assert!(
        !legacy
            .path()
            .join(format!("{STATE_DB_FILENAME}-wal"))
            .exists()
    );
    assert!(
        !legacy
            .path()
            .join(format!("{STATE_DB_FILENAME}-shm"))
            .exists()
    );
}

// ---------------------------------------------------------------------------
// backup_runs
// ---------------------------------------------------------------------------

fn backup_run_draft(name: &str, artifact: Option<&str>) -> BackupRunDraft {
    BackupRunDraft {
        name: name.to_string(),
        source: "/var/lib/app/data.db".to_string(),
        destination_path: artifact.map(|s| s.to_string()),
        size_bytes: artifact.map(|_| 42),
        status: if artifact.is_some() {
            BackupRunStatus::Success
        } else {
            BackupRunStatus::Failed
        },
        error: artifact.map(|_| None).unwrap_or(Some("boom".to_string())),
        started_at: "2026-08-01T00:00:00Z".to_string(),
        finished_at: "2026-08-01T00:00:01Z".to_string(),
    }
}

#[test]
fn recorded_runs_round_trip_through_the_state_store() {
    let store = StateStore::open_in_memory().expect("store");
    let written = store
        .record_backup_run(&backup_run_draft(
            "db",
            Some("/snapshots/data.db.20260801T000000Z"),
        ))
        .expect("insert");

    assert!(written.id > 0);
    let read_back = store.backup_runs("db").expect("history");
    assert_eq!(read_back.len(), 1);
    let row = &read_back[0];
    assert_eq!(row.id, written.id);
    assert_eq!(row.name, "db");
    assert_eq!(row.source, "/var/lib/app/data.db");
    assert_eq!(
        row.destination_path.as_deref(),
        Some("/snapshots/data.db.20260801T000000Z")
    );
    assert_eq!(row.size_bytes, Some(42));
    assert_eq!(row.status, BackupRunStatus::Success);
    assert_eq!(row.error, None);
    assert_eq!(row.started_at, "2026-08-01T00:00:00Z");
    assert_eq!(row.finished_at, "2026-08-01T00:00:01Z");
}

#[test]
fn a_run_that_copied_nothing_reads_back_as_written_and_replaces_the_one_before_it() {
    let store = StateStore::open_in_memory().expect("store");
    let quiet = |name: &str, status| BackupRunDraft {
        status,
        error: None,
        ..backup_run_draft(name, None)
    };
    store
        .record_backup_run(&backup_run_draft("db", Some("/snapshots/a")))
        .expect("success");
    store
        .record_backup_run(&backup_run_draft("db", None))
        .expect("failure");
    store
        .record_backup_run(&quiet("other", BackupRunStatus::Unchanged))
        .expect("another unit");
    store
        .record_backup_run(&quiet("db", BackupRunStatus::SourceMissing))
        .expect("missing");
    let kept = store
        .record_backup_run(&quiet("db", BackupRunStatus::Unchanged))
        .expect("unchanged");
    assert!(kept.is_clean());

    store.drop_earlier_idle_backup_runs(&kept).expect("drop");

    let statuses = |name: &str| -> Vec<BackupRunStatus> {
        store
            .backup_runs(name)
            .expect("history")
            .into_iter()
            .map(|run| run.status)
            .collect()
    };
    assert_eq!(
        statuses("db"),
        [
            BackupRunStatus::Unchanged,
            BackupRunStatus::Failed,
            BackupRunStatus::Success
        ]
    );
    assert_eq!(statuses("other"), [BackupRunStatus::Unchanged]);
    let missing = store
        .record_backup_run(&quiet("db", BackupRunStatus::SourceMissing))
        .expect("missing");
    assert_eq!(
        store
            .latest_backup_run("db")
            .expect("latest")
            .map(|r| r.status),
        Some(missing.status)
    );
}

#[test]
fn a_failed_run_persists_null_artifact_columns() {
    let store = StateStore::open_in_memory().expect("store");
    store
        .record_backup_run(&backup_run_draft("db", None))
        .expect("insert");

    let row = &store.backup_runs("db").expect("history")[0];
    assert_eq!(row.destination_path, None);
    assert_eq!(row.size_bytes, None);
    assert_eq!(row.status, BackupRunStatus::Failed);
    assert_eq!(row.error.as_deref(), Some("boom"));
    assert!(!row.has_artifact());
}

#[test]
fn backup_runs_are_returned_newest_first_and_scoped_by_name() {
    let store = StateStore::open_in_memory().expect("store");
    let a1 = store
        .record_backup_run(&backup_run_draft("alpha", Some("/a1")))
        .expect("insert");
    store
        .record_backup_run(&backup_run_draft("beta", Some("/b1")))
        .expect("insert");
    let a2 = store
        .record_backup_run(&backup_run_draft("alpha", Some("/a2")))
        .expect("insert");

    let alpha = store.backup_runs("alpha").expect("history");
    assert_eq!(
        alpha.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![a2.id, a1.id]
    );
    assert_eq!(store.backup_runs("beta").expect("history").len(), 1);
}

#[test]
fn latest_backup_run_reports_the_newest_or_none() {
    let store = StateStore::open_in_memory().expect("store");
    assert!(store.latest_backup_run("db").expect("query").is_none());

    store
        .record_backup_run(&backup_run_draft("db", Some("/one")))
        .expect("insert");
    let newest = store
        .record_backup_run(&backup_run_draft("db", Some("/two")))
        .expect("insert");

    let latest = store.latest_backup_run("db").expect("query").expect("row");
    assert_eq!(latest.id, newest.id);
    assert_eq!(latest.destination_path.as_deref(), Some("/two"));
}

#[test]
fn delete_backup_run_removes_only_that_row() {
    let store = StateStore::open_in_memory().expect("store");
    let first = store
        .record_backup_run(&backup_run_draft("db", Some("/one")))
        .expect("insert");
    let second = store
        .record_backup_run(&backup_run_draft("db", Some("/two")))
        .expect("insert");

    store.delete_backup_run(first.id).expect("delete");

    let rows = store.backup_runs("db").expect("history");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, second.id);
}

#[test]
fn an_unrecognized_persisted_status_reads_as_failed() {
    let store = StateStore::open_in_memory().expect("store");
    let row = store
        .record_backup_run(&backup_run_draft("db", Some("/one")))
        .expect("insert");
    store
        .conn
        .execute(
            "UPDATE backup_runs SET status = 'nonsense' WHERE id = ?1",
            rusqlite::params![row.id],
        )
        .expect("corrupt the row");

    let read_back = &store.backup_runs("db").expect("history")[0];
    assert_eq!(read_back.status, BackupRunStatus::Failed);
}

// ---------------------------------------------------------------------------
// bootstrapped_managers
// ---------------------------------------------------------------------------

#[test]
fn bootstrap_path_dirs_round_trip_preserves_order() {
    let store = StateStore::open_in_memory().unwrap();
    let dirs = vec![
        "/opt/homebrew/bin".to_string(),
        "/opt/homebrew/sbin".to_string(),
    ];
    store.record_bootstrapped_path_dirs("brew", &dirs).unwrap();

    // The generated env file's content is hashed and compared on every
    // reconcile tick, so a reordered read would be reported as drift forever.
    assert_eq!(
        store.bootstrapped_managers().unwrap(),
        vec![("brew".to_string(), dirs)]
    );
}

#[test]
fn bootstrap_path_dirs_replaces_an_earlier_record_for_the_same_manager() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_bootstrapped_path_dirs("brew", &["/usr/local/bin".to_string()])
        .unwrap();
    store
        .record_bootstrapped_path_dirs("brew", &["/opt/homebrew/bin".to_string()])
        .unwrap();

    // A re-bootstrap that lands in a different prefix must not leave the old
    // prefix on PATH alongside the new one.
    assert_eq!(
        store.bootstrapped_managers().unwrap(),
        vec![("brew".to_string(), vec!["/opt/homebrew/bin".to_string()])]
    );
}

#[test]
fn adding_a_created_dir_keeps_the_recorded_dirs_and_their_order() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_bootstrapped_path_dirs(
            "brew",
            &[
                "/opt/homebrew/bin".to_string(),
                "/opt/homebrew/sbin".to_string(),
            ],
        )
        .unwrap();
    store
        .add_bootstrapped_path_dirs("brew", &["/opt/homebrew/opt/bin".to_string()])
        .unwrap();
    // Adding one the row already holds must not move it or repeat it: the env
    // file built from this row is hashed and compared every tick.
    store
        .add_bootstrapped_path_dirs("brew", &["/opt/homebrew/bin".to_string()])
        .unwrap();

    assert_eq!(
        store.bootstrapped_managers().unwrap(),
        vec![(
            "brew".to_string(),
            vec![
                "/opt/homebrew/bin".to_string(),
                "/opt/homebrew/sbin".to_string(),
                "/opt/homebrew/opt/bin".to_string(),
            ]
        )]
    );
}

#[test]
fn adding_a_created_dir_for_an_unrecorded_manager_starts_the_row() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .add_bootstrapped_path_dirs("npm", &["/home/u/.npm-global/bin".to_string()])
        .unwrap();

    // The user installed npm themselves, so no bootstrap ever wrote a row —
    // the prefix cfgd made still has to reach the generated env file.
    assert_eq!(
        store.bootstrapped_managers().unwrap(),
        vec![(
            "npm".to_string(),
            vec!["/home/u/.npm-global/bin".to_string()]
        )]
    );
}

#[test]
fn bootstrap_path_dirs_orders_managers_deterministically() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_bootstrapped_path_dirs("npm", &["/home/u/.npm-global/bin".to_string()])
        .unwrap();
    store
        .record_bootstrapped_path_dirs("brew", &["/opt/homebrew/bin".to_string()])
        .unwrap();

    let names: Vec<String> = store
        .bootstrapped_managers()
        .unwrap()
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    assert_eq!(
        names,
        vec!["brew".to_string(), "npm".to_string()],
        "insertion order must not leak into the read"
    );
}

#[test]
fn bootstrap_path_dirs_skips_an_undecodable_row() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_bootstrapped_path_dirs("brew", &["/opt/homebrew/bin".to_string()])
        .unwrap();
    store
        .conn
        .execute(
            "INSERT INTO bootstrapped_managers (manager, path_dirs, bootstrapped_at)
             VALUES ('npm', 'not-json', '2026-01-01T00:00:00Z')",
            params![],
        )
        .unwrap();

    // One unreadable row must not wedge `cfgd plan`, `cfgd status`, and the
    // daemon tick, all of which read this table.
    assert_eq!(
        store.bootstrapped_managers().unwrap(),
        vec![("brew".to_string(), vec!["/opt/homebrew/bin".to_string()])]
    );
}

// ---------------------------------------------------------------------------
// package_manager_prefixes
// ---------------------------------------------------------------------------

#[test]
fn package_manager_prefix_returns_none_when_nothing_recorded() {
    let store = StateStore::open_in_memory().unwrap();
    assert_eq!(store.package_manager_prefix("npm").unwrap(), None);
}

#[test]
fn package_manager_prefix_round_trips_prefix_and_fallback_flag() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_package_manager_prefix("npm", "/home/u/.npm-global", true)
        .unwrap();

    assert_eq!(
        store.package_manager_prefix("npm").unwrap(),
        Some(("/home/u/.npm-global".to_string(), true))
    );
}

#[test]
fn package_manager_prefix_replaces_an_earlier_record_for_the_same_manager() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_package_manager_prefix("npm", "/usr/local", false)
        .unwrap();
    store
        .record_package_manager_prefix("npm", "/home/u/.npm-global", true)
        .unwrap();

    // A prefix that was writable on an earlier run but isn't any more must
    // not leave the stale writable-prefix record readable alongside the new
    // fallback one — every later operation resolves through this row.
    assert_eq!(
        store.package_manager_prefix("npm").unwrap(),
        Some(("/home/u/.npm-global".to_string(), true))
    );
}

#[test]
fn package_manager_prefix_is_scoped_per_manager() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_package_manager_prefix("npm", "/home/u/.npm-global", true)
        .unwrap();
    store
        .record_package_manager_prefix("pipx", "/home/u/.local/pipx", false)
        .unwrap();

    assert_eq!(
        store.package_manager_prefix("npm").unwrap(),
        Some(("/home/u/.npm-global".to_string(), true))
    );
    assert_eq!(
        store.package_manager_prefix("pipx").unwrap(),
        Some(("/home/u/.local/pipx".to_string(), false))
    );
}

/// A rollback undoes a system setting only when the journal says it changed files
/// alone and every one of them was put back.
#[test]
fn a_system_setting_is_undone_only_by_putting_back_every_file_it_changed() {
    let restored = std::collections::HashSet::from(["/etc/a".to_string(), "/etc/b".to_string()]);
    for (action_type, changed, undone) in [
        ("system", Some(r#"["/etc/a","/etc/b"]"#), true),
        ("system", Some("[]"), true),
        ("system", Some(r#"["/etc/a","/etc/c"]"#), false),
        // Something outside a file, or a row of an earlier version.
        ("system", None, false),
        ("package", Some(r#"["/etc/a"]"#), false),
    ] {
        let entry = JournalEntry {
            id: 1,
            apply_id: 1,
            action_index: 0,
            completion_index: Some(0),
            phase: "system".to_string(),
            action_type: action_type.to_string(),
            resource_id: "environment.EDITOR".to_string(),
            pre_state: None,
            post_state: changed.map(str::to_string),
            status: "success".to_string(),
            error: None,
            started_at: String::new(),
            completed_at: None,
            script_output: None,
        };
        assert_eq!(
            entry.is_undone_by(&restored),
            undone,
            "{action_type}, {changed:?}"
        );
    }
}

#[test]
fn journal_entry_is_file_work_covers_module_file_deploys() {
    let entry = |phase: &str, action_type: &str, resource_id: &str| JournalEntry {
        id: 1,
        apply_id: 1,
        action_index: 0,
        completion_index: Some(0),
        phase: phase.to_string(),
        action_type: action_type.to_string(),
        resource_id: resource_id.to_string(),
        pre_state: None,
        post_state: None,
        status: "success".to_string(),
        error: None,
        started_at: String::new(),
        completed_at: None,
        script_output: None,
    };

    // The three original disjuncts.
    assert!(entry("files", "file", "~/.gitconfig").is_file_work());
    assert!(entry("modules", "file", "~/.tmux.conf").is_file_work());
    assert!(entry("modules", "unknown", "file:~/.vimrc").is_file_work());

    // Module file deploys journal as module:<name>:files:<n> — action_type
    // "module", id "<name>:files:<n>". Their writes are restored from
    // file_backups, so rollback must not list them as unrecoverable.
    assert!(entry("modules", "module", "nvim:files:3").is_file_work());

    // Other module verbs stay non-file work.
    assert!(!entry("modules", "module", "nvim:script").is_file_work());
    assert!(!entry("modules", "module", "nvim:skip").is_file_work());
    assert!(!entry("modules", "module", "nvim:packages:fd,rg").is_file_work());
    assert!(!entry("packages", "package", "apt:install:sl").is_file_work());

    // Env write/inject rows journal as action_type "env" with the target
    // path as the id (the write/inject verb is dropped by the two-colon
    // parse). Their pre-states are captured through `action_target_path`
    // into file_backups, so rollback restores them and must not list them
    // as unrecoverable.
    assert!(entry("env", "env", "/home/u/.cfgd.env").is_file_work());
    assert!(entry("env", "env", "~/.bashrc").is_file_work());

    // The one env row with no file behind it: the live-session refresh
    // (`env:session:refresh` parses to id "refresh"). Session-manager state
    // has no backup, so it stays in the unrecoverable report.
    assert!(!entry("env", "env", "refresh").is_file_work());
}

#[test]
fn is_file_work_classifies_by_resource_identity_not_phase() {
    let entry = |phase: &str, action_type: &str, resource_id: &str| JournalEntry {
        id: 1,
        apply_id: 1,
        action_index: 0,
        completion_index: Some(0),
        phase: phase.to_string(),
        action_type: action_type.to_string(),
        resource_id: resource_id.to_string(),
        pre_state: None,
        post_state: None,
        status: "success".to_string(),
        error: None,
        started_at: String::new(),
        completed_at: None,
        script_output: None,
    };

    // A module's encryption/strategy skip is planned into the `files` phase and
    // writes nothing. Under a phase term it would be reported as restorable
    // file work and rollback would claim to have undone a write that never
    // happened.
    assert!(!entry("files", "module", "nvim:skip").is_file_work());
    assert!(!entry("files", "package", "brew:install:fd").is_file_work());
    assert!(!entry("files", "script", "post:setup.sh").is_file_work());

    // The identity terms answer the same in the re-routed phase as they did in
    // `modules`, which is the whole point of keying on identity.
    assert!(entry("files", "module", "nvim:files:3").is_file_work());
    assert!(entry("packages", "file", "~/.gitconfig").is_file_work());
    assert!(entry("post-scripts", "unknown", "file:~/.vimrc").is_file_work());
}

#[test]
fn open_pins_wal_and_normal_synchronous() {
    let dir = tempfile::tempdir().unwrap();
    let store = StateStore::open(&dir.path().join("state.db")).unwrap();

    let journal_mode: String = store
        .conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    let synchronous: i64 = store
        .conn
        .query_row("PRAGMA synchronous", [], |r| r.get(0))
        .unwrap();

    // NORMAL is 1; the default FULL is 2. The two answers are asserted
    // together because `synchronous=NORMAL` is only safe under WAL — read
    // separately, either one could be right while the pair is wrong.
    assert_eq!(journal_mode.to_lowercase(), "wal");
    assert_eq!(synchronous, 1);
}

/// A store copied with its `-wal` file and without its `-shm` file: SQLite's
/// ordinary read-only open creates the missing `-shm`, so the open refuses
/// the store and leaves every file as it found it.
#[test]
fn a_read_only_open_creates_no_shm_beside_a_wal_that_lacks_one() {
    let live = tempfile::tempdir().unwrap();
    let writer = StateStore::open(&live.path().join(STATE_DB_FILENAME)).unwrap();
    writer
        .conn
        .execute_batch("CREATE TABLE probe (x); INSERT INTO probe VALUES (1);")
        .unwrap();
    let copy = tempfile::tempdir().unwrap();
    for name in [
        STATE_DB_FILENAME.to_string(),
        format!("{STATE_DB_FILENAME}-wal"),
    ] {
        // Read and written, since a copy of a file another handle holds open
        // for writing is a sharing violation on Windows.
        let bytes = std::fs::read(live.path().join(&name)).unwrap();
        std::fs::write(copy.path().join(&name), bytes).unwrap();
    }
    let db = copy.path().join(STATE_DB_FILENAME);
    let shm = copy.path().join(format!("{STATE_DB_FILENAME}-shm"));

    assert!(StateStore::open_read_only(&db).is_err());
    assert!(
        !shm.exists(),
        "the read-only open created {}",
        shm.display()
    );

    drop(writer);
}

#[test]
fn an_upgrade_marks_a_recorded_link_unless_cfgd_wrote_through_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_DB_FILENAME);
    let store = StateStore::open(&path).unwrap();
    let id = store
        .record_apply("test", "hash", ApplyStatus::Success, None)
        .unwrap();
    let mut found = crate::FileState {
        content: b"text".to_vec(),
        content_hash: "h".into(),
        permissions: None,
        is_symlink: true,
        symlink_target: Some("/elsewhere".into()),
        oversized: false,
    };
    for file in ["/link", "/rc", "/patched"] {
        store.store_file_backup(id, file, &found).unwrap();
    }
    // The profile's own patch: the link ahead of the write, then its content.
    // `/relinked` led elsewhere before cfgd deployed its link, and `/again` is
    // the link of a module since removed, which was deployed twice. `/moved` was
    // patched by the profile before a module took it over, and `/both` is a link
    // the profile and a module each deployed in one apply.
    let mut ahead = found.clone();
    ahead.content_hash.clear();
    for (file, led_to) in [
        ("/profile", "/elsewhere"),
        ("/relinked", "/before"),
        ("/again", "/elsewhere"),
        ("/moved", "/elsewhere"),
        ("/both", "/elsewhere"),
    ] {
        ahead.symlink_target = Some(led_to.into());
        store.store_file_backup(id, file, &ahead).unwrap();
        store.store_file_backup(id, file, &found).unwrap();
    }
    for (file, source) in [("/profile", "local"), ("/relinked", "acme")] {
        store
            .journal_begin(id, 1, "Files", "file", file, None)
            .unwrap();
        store
            .upsert_managed_resource("file", file, "file", None, source, None, Some(id))
            .unwrap();
    }
    store.store_absent_backup(id, "/both").unwrap();
    for file in ["/moved", "/both"] {
        store
            .journal_begin(id, 1, "Files", "file", file, None)
            .unwrap();
        store
            .upsert_module_file("m", file, "h", "Symlink", id)
            .unwrap();
    }
    found.content_hash.clear();
    store.store_file_backup(id, "/bare", &found).unwrap();
    store
        .journal_begin(id, 0, "Bootstrap", "env", "/rc", None)
        .unwrap();
    store
        .upsert_module_file("m", "/patched", "h", "Patch", id)
        .unwrap();
    rewind_schema_version(&store, 35);
    drop(store);

    let store = StateStore::open(&path).unwrap();
    for (file, older) in [
        ("/link", true),
        ("/rc", false),
        ("/patched", false),
        ("/profile", false),
        ("/relinked", true),
        ("/again", true),
        ("/moved", false),
        ("/both", true),
        ("/bare", false),
    ] {
        let record = store
            .get_apply_backups(id)
            .unwrap()
            .into_iter()
            .rfind(|record| record.file_path == file && record.existed)
            .unwrap();
        assert_eq!(record.from_older, older, "{file}");
    }
    let limited: Vec<String> = store
        .conn
        .prepare("SELECT file_path FROM delivery_limits WHERE source = ''")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(limited, ["/profile"], "only a file of the local config");
}

#[test]
fn a_store_behind_the_current_schema_is_not_current() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STATE_DB_FILENAME);
    let store = StateStore::open(&path).unwrap();
    assert!(store.schema_is_current().unwrap());
    store
        .conn
        .execute("UPDATE schema_version SET version = 27", [])
        .unwrap();
    assert!(
        !StateStore::open_read_only(&path)
            .unwrap()
            .schema_is_current()
            .unwrap()
    );
}

/// A second connection on a database still in rollback mode, holding its
/// write lock: the state a fresh `state.db` is in while another process is
/// creating it.
fn hold_rollback_write_lock(path: &Path) -> Connection {
    let holder = Connection::open(path).unwrap();
    holder
        .execute_batch("CREATE TABLE IF NOT EXISTS probe (x); BEGIN IMMEDIATE;")
        .unwrap();
    let mode: String = holder
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        mode.to_lowercase(),
        "delete",
        "the holder must be in rollback mode"
    );
    holder
}

/// Where [`hand_off_to_holder`] tells the lock holder it is waiting.
static TELL_HOLDER: std::sync::Mutex<Option<std::sync::mpsc::Sender<&'static str>>> =
    std::sync::Mutex::new(None);
/// Where [`hand_off_to_holder`] hears that the holder has released its lock.
static HOLDER_RELEASED: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// A busy handler that, on its first call, tells the lock holder the waiting
/// connection is inside the handler and blocks until the holder commits, so
/// the lock is released only once SQLite has actually asked to wait.
fn hand_off_to_holder(attempt: i32) -> bool {
    let released = HOLDER_RELEASED.lock().unwrap().take();
    if let Some(released) = released {
        if let Some(tell) = TELL_HOLDER.lock().unwrap().take() {
            let _ = tell.send("busy handler");
        }
        let _ = released.recv();
    }
    // A bound keeps a lock that is somehow never released from spinning the
    // test forever once the handoff is spent.
    attempt < 1000
}

#[test]
fn switch_to_wal_waits_in_the_busy_handler_while_another_connection_writes_the_fresh_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let holder = hold_rollback_write_lock(&path);
    let (tell_holder, holder_hears) = std::sync::mpsc::channel();
    let (released, released_rx) = std::sync::mpsc::channel();
    *TELL_HOLDER.lock().unwrap() = Some(tell_holder.clone());
    *HOLDER_RELEASED.lock().unwrap() = Some(released_rx);
    let release = std::thread::spawn(move || {
        let first = holder_hears.recv().unwrap();
        holder.execute_batch("COMMIT").unwrap();
        let _ = released.send(());
        first
    });

    let mut conn = Connection::open(&path).unwrap();
    conn.busy_handler(Some(hand_off_to_holder)).unwrap();
    let switched = switch_to_wal(&conn);
    // Wakes a holder the busy handler never reached, so a switch that gave
    // up at once fails the assertion below and the test does not hang.
    let _ = tell_holder.send("switch returned");
    let first = release.join().unwrap();

    assert_eq!(
        first, "busy handler",
        "the switch returned before SQLite ran the busy handler: {switched:?}"
    );
    switched.unwrap_or_else(|e| panic!("switch failed after the lock was released: {e}"));
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
}

#[test]
fn enable_wal_waits_the_whole_busy_timeout_before_it_reports_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let _holder = hold_rollback_write_lock(&path);
    let conn = Connection::open(&path).unwrap();
    let timeout = Duration::from_millis(250);

    let started = std::time::Instant::now();
    let err = enable_wal(&conn, timeout).expect_err("the lock is never released");
    let waited = started.elapsed();

    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy),
        "{err}"
    );
    assert!(
        waited >= timeout,
        "reported the lock after {waited:?}, inside the {timeout:?} busy timeout"
    );
}

/// `enable_wal`, through its `switch_to_wal`, is the one place a production
/// connection switches its journal mode, because a bare
/// `PRAGMA journal_mode=WAL` fails a second process that opens a fresh
/// database at the same moment without waiting on it.
///
/// Every `<crate>/src` under `crates/` is read off the directory, with a floor
/// per root so a tree going dark fails by name. Comment rows are skipped, so
/// prose naming the pragma is not a site.
#[test]
fn every_production_journal_mode_switch_goes_through_enable_wal() {
    use crate::test_helpers::{production_slice_of, rust_sources_under, workspace_root};

    const WALK_ROOTS: &[(&str, usize)] = &[
        // 196 sources `is_test_source` leaves in, less the 3 built only for tests
        // (bin/fake_cosign.rs, output/test_capture.rs, test_helpers.rs).
        ("crates/cfgd-core/src", 193),
        ("crates/cfgd-crd/src", 1),
        ("crates/cfgd-csi/src", 8),
        ("crates/cfgd-operator/src", 42),
        ("crates/cfgd-schema/src", 2),
        ("crates/cfgd-test-fixtures/src", 1),
        ("crates/cfgd/src", 144),
    ];
    const HELPER_FILE: &str = "crates/cfgd-core/src/state/mod.rs";

    let workspace = workspace_root();
    let crates_dir = workspace.join("crates");
    let mut roots: Vec<String> = std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("{}: {e}", crates_dir.display()))
        .map(|entry| {
            entry
                .unwrap_or_else(|e| {
                    panic!(
                        "{}: the walk must read every entry: {e}",
                        crates_dir.display()
                    )
                })
                .path()
                .join("src")
        })
        .filter(|src| src.is_dir())
        .map(|src| crate::to_posix_string(src.strip_prefix(&workspace).unwrap_or(&src)))
        .collect();
    roots.sort();
    let named: Vec<&str> = WALK_ROOTS.iter().map(|(root, _)| *root).collect();
    assert_eq!(roots, named, "the walk roots are every crate's src");

    let mut sites: Vec<String> = Vec::new();
    for (root, floor) in WALK_ROOTS {
        let mut files = 0usize;
        for path in rust_sources_under(&workspace.join(root)) {
            if crate::test_helpers::is_test_source(&path)
                || crate::test_helpers::is_test_only_file(&path)
            {
                continue;
            }
            files += 1;
            let relative = crate::to_posix_string(path.strip_prefix(&workspace).unwrap_or(&path));
            for (n, line) in production_slice_of(&path).lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if line.to_ascii_lowercase().contains("journal_mode") {
                    sites.push(format!("{relative}:{}", n + 1));
                }
            }
        }
        assert!(
            files >= *floor,
            "{root}: walked {files} production sources, floor {floor}"
        );
    }

    // The helper's body, as the rows from its signature to the `}` that closes
    // it at column zero, so a second switch written into the same file is
    // still a site outside it.
    let helper = production_slice_of(&workspace.join(HELPER_FILE));
    let rows: Vec<&str> = helper.lines().collect();
    let opens = rows
        .iter()
        .position(|l| l.starts_with("fn switch_to_wal("))
        .unwrap_or_else(|| panic!("{HELPER_FILE}: no `fn switch_to_wal(`"));
    let closes = opens
        + rows[opens..]
            .iter()
            .position(|l| *l == "}")
            .unwrap_or_else(|| panic!("{HELPER_FILE}: `switch_to_wal` never closes"));
    let inside: Vec<String> = (opens + 1..=closes + 1)
        .map(|n| format!("{HELPER_FILE}:{n}"))
        .collect();

    assert_eq!(
        sites.len(),
        1,
        "journal_mode switches outside enable_wal: {sites:?}"
    );
    assert!(
        inside.contains(&sites[0]),
        "the one journal_mode switch sits outside switch_to_wal: {sites:?}"
    );
}

#[test]
fn in_transaction_batches_every_write_into_one_commit() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let store = StateStore::open(&db_path).unwrap();
    let reader = StateStore::open(&db_path).unwrap();

    store
        .in_transaction(|| {
            store.upsert_managed_resource(
                "file",
                "~/.a",
                "file",
                None,
                "profile:test",
                None,
                None,
            )?;
            store.upsert_managed_resource(
                "file",
                "~/.b",
                "file",
                None,
                "profile:test",
                None,
                None,
            )?;
            // Committed per statement, both rows would already be visible to
            // another connection here; inside one transaction neither is.
            assert!(reader.managed_resources().unwrap().is_empty());
            Ok::<_, CfgdError>(())
        })
        .unwrap();

    assert_eq!(reader.managed_resources().unwrap().len(), 2);
}

#[test]
fn in_transaction_rolls_back_when_the_batch_fails() {
    let store = StateStore::open_in_memory().unwrap();

    let err: Result<()> = store.in_transaction(|| {
        store.upsert_managed_resource("file", "~/.a", "file", None, "profile:test", None, None)?;
        Err(crate::errors::StateError::MigrationFailed {
            message: "batch aborted".to_string(),
        }
        .into())
    });
    assert!(err.is_err());

    // The row written before the failure is gone, and the connection is not
    // left inside an open transaction: the next write commits on its own.
    assert!(store.managed_resources().unwrap().is_empty());
    store
        .upsert_managed_resource("file", "~/.c", "file", None, "profile:test", None, None)
        .unwrap();
    assert_eq!(store.managed_resources().unwrap().len(), 1);
}

/// The apply row's verdict is written inside the bookkeeping batch, so a tail
/// that fails cannot leave a run reading `Success` beside no ownership rows —
/// the next run's declarative prune reads those rows to know what cfgd owns.
#[test]
fn a_failed_bookkeeping_batch_leaves_the_apply_row_in_progress() {
    let store = StateStore::open_in_memory().unwrap();
    let apply_id = store
        .record_apply("work", "hash", ApplyStatus::InProgress, None)
        .unwrap();

    let err: Result<()> = store.in_transaction(|| {
        store.update_apply_status(apply_id, ApplyStatus::Success, Some("{}"))?;
        store.upsert_managed_resource("file", "~/.a", "file", None, "profile:work", None, None)?;
        Err(crate::errors::StateError::MigrationFailed {
            message: "tail aborted".to_string(),
        }
        .into())
    });
    assert!(err.is_err());

    let record = store.get_apply(apply_id).unwrap().expect("apply row");
    assert_eq!(record.status, ApplyStatus::InProgress);
    assert!(store.managed_resources().unwrap().is_empty());
}

#[test]
fn in_transaction_rolls_back_when_the_batch_panics() {
    let store = StateStore::open_in_memory().unwrap();

    let prior_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.in_transaction::<(), CfgdError>(|| {
            store.upsert_managed_resource(
                "file",
                "~/.a",
                "file",
                None,
                "profile:test",
                None,
                None,
            )?;
            panic!("batch panicked");
        })
    }));
    std::panic::set_hook(prior_hook);
    assert!(unwound.is_err());

    assert!(store.managed_resources().unwrap().is_empty());
    store
        .upsert_managed_resource("file", "~/.c", "file", None, "profile:test", None, None)
        .unwrap();
    assert_eq!(store.managed_resources().unwrap().len(), 1);
}

/// A failed batch clears the nesting flag via the guard's `Drop`, so a
/// second, sequential `in_transaction` call right after a failure must not
/// find the flag still set and trip the nesting assert.
#[test]
fn sequential_transactions_after_a_failed_one_still_pass_the_assert() {
    let store = StateStore::open_in_memory().unwrap();

    let err: Result<()> = store.in_transaction(|| {
        store.upsert_managed_resource("file", "~/.a", "file", None, "profile:test", None, None)?;
        Err(crate::errors::StateError::MigrationFailed {
            message: "batch aborted".to_string(),
        }
        .into())
    });
    assert!(err.is_err());

    // Would trip the debug_assert in `in_transaction` if the failed call
    // above had left the nesting flag set.
    store
        .in_transaction(|| {
            store.upsert_managed_resource("file", "~/.c", "file", None, "profile:test", None, None)
        })
        .unwrap();
    assert_eq!(store.managed_resources().unwrap().len(), 1);
}

/// A nested call — `in_transaction` invoked from inside `f` — panics in a
/// debug build, naming the rule the rustdoc documents, rather than surfacing
/// as the inner `BEGIN`'s generic database error.
#[cfg(debug_assertions)]
#[test]
fn a_nested_in_transaction_call_panics_naming_the_rule() {
    let store = StateStore::open_in_memory().unwrap();

    let prior_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        store.in_transaction::<(), CfgdError>(|| {
            store.in_transaction(|| Ok::<_, CfgdError>(()))?;
            Ok(())
        })
    }));
    std::panic::set_hook(prior_hook);

    let payload = unwound.expect_err("a nested call must panic, not silently proceed");
    let message = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .expect("panic payload must be a string");
    assert!(
        message.contains("does not nest"),
        "panic message must name the rule: {message}"
    );
}

/// An upsert refreshes its own timestamp. `module_state` bound `installed_at`
/// only on INSERT, so `Last Applied` on `cfgd status` reported the moment the
/// module was FIRST seen and never moved again, however many applies ran over
/// it — a row that looks stale on a machine that is perfectly current.
///
/// A conflict target whose timestamp is genuinely a first-seen instant says so
/// with a `// stamp-ok: <why>` marker on the SQL or the line above it.
#[test]
fn every_upsert_refreshes_its_own_timestamp() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/state");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("the state module is checked out")
        .map(|entry| {
            entry
                .expect("the walk must read every directory entry")
                .path()
        })
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter(|p| !crate::test_helpers::is_test_source(p))
        .collect();
    files.sort();
    let mut upserts = 0usize;
    let mut offenders = Vec::new();
    for path in files {
        let body = crate::test_helpers::production_slice_of(&path);
        let lines: Vec<&str> = body.lines().collect();
        for (at, _) in body.match_indices("ON CONFLICT") {
            upserts += 1;
            // The SET list runs to the end of the SQL string literal.
            let set = body[at..]
                .split_once('"')
                .map(|(head, _)| head)
                .unwrap_or(&body[at..]);
            let stamped = set.contains("_at =")
                || set.contains("timestamp =")
                || set.contains("last_applied =")
                || set.contains("last_fetched =");
            let n = body[..at].matches('\n').count();
            let hatched = crate::test_helpers::carries_hatch(lines[n], "// stamp-ok:")
                || n.checked_sub(1)
                    .is_some_and(|p| crate::test_helpers::carries_hatch(lines[p], "// stamp-ok:"));
            if !stamped && !hatched {
                offenders.push(format!("{}:{}", path.display(), n + 1));
            }
        }
    }
    assert!(
        upserts >= 8,
        "the walk no longer reaches the state store's upserts — it found {upserts}"
    );
    assert!(
        offenders.is_empty(),
        "an upsert refreshes the timestamp its own readers report, or says why \
         the stamp is a first-seen instant with a `// stamp-ok:` marker:\n{}",
        offenders.join("\n")
    );
}

/// A second apply re-stamps `installed_at`, which is what `Last Applied`
/// reports. Back-dating the row and upserting again is the only way to observe
/// it: the stamp has second resolution, so two upserts in one test tick are
/// indistinguishable however many times they run.
#[test]
fn a_second_apply_advances_the_module_stamp() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .upsert_module_state("nvim", None, "pkgh", "fileh", None, "installed")
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE module_state SET installed_at = '2020-01-01T00:00:00Z' WHERE module_name = 'nvim'",
            [],
        )
        .unwrap();

    store
        .upsert_module_state("nvim", None, "pkgh2", "fileh2", None, "installed")
        .unwrap();

    let record = store
        .module_states()
        .unwrap()
        .into_iter()
        .find(|r| r.module_name == "nvim")
        .expect("the module was upserted twice");
    assert_ne!(
        record.installed_at, "2020-01-01T00:00:00Z",
        "the second apply must re-stamp the row, not leave the first-seen instant"
    );
}

/// The four promises the store makes about a recorded answer: the same
/// question is reused, a later answer replaces the one whose question it
/// moved past, two spellings of one config file are one row, and a column
/// that no longer decodes covers nothing. The answer is per (config file,
/// apiVersion) pair and per QUESTION: a later release offering a key the
/// recorded answer never covered asks again, which is what keeps "asked
/// once" from meaning "never asked after the first upgrade".
#[test]
fn a_recorded_migration_answer_is_reused_only_for_the_keys_it_covered() {
    let store = StateStore::open_in_memory().unwrap();
    let offered = vec!["spec.migrationPolicy".to_string()];
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &offered)
            .unwrap(),
        None
    );

    store
        .record_migration_answer(
            Path::new("/c/cfgd.yaml"),
            "cfgd.io/v1alpha1",
            false,
            &offered,
        )
        .unwrap();
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &offered)
            .unwrap(),
        Some(false),
        "the same question is not asked twice"
    );

    let wider = vec![
        "spec.migrationPolicy".to_string(),
        "spec.newerField".to_string(),
    ];
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &wider)
            .unwrap(),
        None,
        "a key the recorded answer never covered is a new question"
    );
    assert_eq!(
        store
            .migration_answer(Path::new("/other/cfgd.yaml"), "cfgd.io/v1alpha1", &offered)
            .unwrap(),
        None,
        "the answer is keyed on the config file"
    );

    store
        .record_migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", true, &wider)
        .unwrap();
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &wider)
            .unwrap(),
        Some(true),
        "a later answer replaces the one whose question it moved past"
    );
    assert_eq!(
        store
            .migration_answer(Path::new("/c/../c/cfgd.yaml"), "cfgd.io/v1alpha1", &wider)
            .unwrap(),
        Some(true),
        "two spellings of one file are one row"
    );
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &[])
            .unwrap(),
        None,
        "a question naming no key has no answer"
    );
    store
        .conn
        .execute("UPDATE config_migrations SET offered_keys = 'not json'", [])
        .unwrap();
    assert_eq!(
        store
            .migration_answer(Path::new("/c/cfgd.yaml"), "cfgd.io/v1alpha1", &wider)
            .unwrap(),
        None,
        "a column that no longer decodes covers nothing"
    );
}

/// Tracking rows as real stores hold them, with the `kind` and `manager`
/// migration 29 must backfill for each. The first eleven are copied from real
/// stores: the dev host's live store, the FreeBSD npm run's `status -o json`,
/// and the legacy copy `migrate_state_db` left behind. The rest cover the arms
/// no real store held a row for.
const KIND_BACKFILL_ROWS: &[(&str, &str, &str, Option<&str>)] = &[
    ("env", "/root/.bashrc", "env-rc", None),
    ("env", "/root/.bashrc:skipped", "env-rc", None),
    ("env", "/root/.zshenv", "env-rc", None),
    ("env", "/root/.cfgd.env", "env", None),
    ("env", "/root/.config/environment.d/cfgd.conf", "env", None),
    ("env", "refresh", "env-session", None),
    ("module", "test-mod:files:1", "file", None),
    ("module", "npmtest:packages:cowsay", "package", None),
    // A pre-grammar id with no module name: its facet is the package list,
    // so nothing names it a package.
    (
        "module",
        "packages:neovim,fd,zoxide,node,pipx,go,sops,age",
        "module",
        None,
    ),
    ("package", "npm/cowsay", "package", Some("npm")),
    (
        "file",
        "/tmp/tmp.oJsVi0REHk/init-home/.gitconfig",
        "file",
        None,
    ),
    ("module", "nvim:script", "script", None),
    // A skipped package manager's row installed nothing, so it has no
    // manager; the id carries no `/` to read one from.
    ("package", "apt:skip", "package", None),
    (
        "env",
        "/Users/me/Library/LaunchAgents/com.cfgd.user-environment.plist",
        "env",
        None,
    ),
    (
        "env",
        "/home/me/.config/fish/conf.d/cfgd-env.fish",
        "env",
        None,
    ),
    (
        "env",
        "C:/Users/me/Documents/PowerShell/.cfgd-env.ps1",
        "env",
        None,
    ),
    // A package id with no manager half records no manager.
    ("package", "/orphan", "package", None),
];

/// Migration 29 gives every existing tracking row the kind and manager a fresh
/// apply would record, so `status -o json` and the table agree on rows written
/// before the columns existed.
#[test]
fn migration_29_backfills_kind_and_manager_as_the_writer_records_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        // Hardcoded: this test means "replay the kind backfill", so a later
        // migration must not re-point it through `MIGRATIONS.len() - 1`.
        rewind_schema_version(&store, 29);
        for (rtype, rid, _, _) in KIND_BACKFILL_ROWS {
            store
                .conn
                .execute(
                    "INSERT INTO managed_resources (resource_type, resource_id, source)
                     VALUES (?1, ?2, 'local')",
                    params![rtype, rid],
                )
                .unwrap();
        }
    }

    let state = StateStore::open(&path).unwrap();
    assert_eq!(state.schema_version().unwrap(), MIGRATIONS.len());
    let rows = state.managed_resources().unwrap();
    assert_eq!(rows.len(), KIND_BACKFILL_ROWS.len(), "{rows:?}");
    for (rtype, rid, kind, manager) in KIND_BACKFILL_ROWS {
        let row = rows
            .iter()
            .find(|r| r.resource_type == *rtype && r.resource_id == *rid)
            .unwrap_or_else(|| panic!("row ({rtype}, {rid}) survives the migration"));
        assert_eq!(row.kind.as_deref(), Some(*kind), "kind of ({rtype}, {rid})");
        assert_eq!(
            row.kind.as_deref(),
            Some(crate::reconciler::recorded_resource_kind(rtype, rid)),
            "the backfill and the apply-time writer disagree on ({rtype}, {rid})"
        );
        assert_eq!(
            row.manager.as_deref(),
            *manager,
            "manager of ({rtype}, {rid})"
        );
    }
}

/// Whether `id` is a canonical lowercase UUIDv4: the version nibble is `4`
/// and the variant nibble is one of `8`/`9`/`a`/`b`. Shared so a mask bug in
/// the migration's SQL (`state/mod.rs`'s variant-nibble expression) is judged
/// the same way whether it minted one id or two hundred.
fn assert_uuid_v4(id: &str) {
    let bytes = id.as_bytes();
    assert!(
        id.len() == 36
            && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
            && bytes[14] == b'4'
            && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
            && id
                .chars()
                .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "the identity is a canonical lowercase UUIDv4: {id}"
    );
}

/// Migration 30 gives a store that predates it an identity, once: re-opening
/// the upgraded store reads the same id back and mints no second one,
/// because a saved plan compares against it.
#[test]
fn migration_30_mints_one_store_identity_and_reopening_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = StateStore::open(&path).unwrap();
        store
            .conn
            .execute_batch("DROP TABLE store_identity")
            .unwrap();
        // Hardcoded: this test means "replay the identity mint", so a later
        // migration must not re-point it through `MIGRATIONS.len() - 1`.
        rewind_schema_version(&store, 30);
    }

    let upgraded = StateStore::open(&path).unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), MIGRATIONS.len());
    let rows: i64 = upgraded
        .conn
        .query_row("SELECT COUNT(*) FROM store_identity", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1, "the upgrade mints exactly one identity");
    let id = upgraded.store_id().unwrap();
    assert_uuid_v4(&id);
    drop(upgraded);

    let reopened = StateStore::open(&path).unwrap();
    assert_eq!(
        reopened.store_id().unwrap(),
        id,
        "re-opening reads the minted identity back"
    );
    assert_ne!(
        StateStore::open(&dir.path().join("other.db"))
            .unwrap()
            .store_id()
            .unwrap(),
        id,
        "a fresh store mints its own"
    );

    // The guard keeps a replayed migration from minting a second row: rewind
    // past it without dropping the table this time, so the INSERT's own
    // WHERE NOT EXISTS is what stands between one row and two.
    rewind_schema_version(&reopened, 30);
    drop(reopened);
    let replayed = StateStore::open(&path).unwrap();
    let rows_after_replay: i64 = replayed
        .conn
        .query_row("SELECT COUNT(*) FROM store_identity", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        rows_after_replay, 1,
        "a replayed migration mints no second identity"
    );
    assert_eq!(
        replayed.store_id().unwrap(),
        id,
        "the replayed migration keeps the original identity"
    );
}

/// One store's shape is not enough to catch a wrong variant-nibble mask: a
/// bad mask lands on the right nibble by chance about half the time. Two
/// hundred stores with no identity each run migration 30's SQL, so a wrong mask
/// has a 2^-200 chance of passing.
#[test]
fn migration_30_mints_a_v4_shape_id_on_two_hundred_fresh_stores() {
    for _ in 0..200 {
        let store = StateStore::open_in_memory().unwrap();
        store
            .conn
            .execute_batch("DROP TABLE store_identity")
            .unwrap();
        store.conn.execute_batch(MIGRATIONS[30]).unwrap();
        assert_uuid_v4(&store.store_id().unwrap());
    }
}

/// Every store in memory shares the one identity a plan replay recognises.
#[test]
fn a_store_in_memory_carries_the_fixed_identity() {
    let store = StateStore::open_in_memory().unwrap();
    assert_eq!(store.store_id().unwrap(), MEMORY_STORE_ID);
}

/// A store whose identity row is gone reports it. Minting one on read would
/// give two reads of one store two answers.
#[test]
fn a_store_with_no_identity_row_is_an_error_on_read() {
    let store = StateStore::open_in_memory().unwrap();
    store
        .conn
        .execute("DELETE FROM store_identity", [])
        .unwrap();
    let err = store.store_id().unwrap_err();
    assert!(
        matches!(
            err,
            crate::errors::CfgdError::State(crate::errors::StateError::IdentityMissing)
        ),
        "{err}"
    );
}

/// Two rows stamped in the same second come back newest first. The stamps have
/// one-second resolution, so without the `id` tiebreak their order is
/// whatever SQLite's sort leaves them in.
#[test]
fn same_second_rows_list_newest_first() {
    const SAME_SECOND: &str = "2026-01-01T00:00:00Z";
    let store = StateStore::open_in_memory().unwrap();
    store
        .record_drift("file", "older", None, None, "local")
        .unwrap();
    store
        .record_drift("file", "newer", None, None, "local")
        .unwrap();
    for resource in ["older", "newer"] {
        store
            .upsert_pending_decision("acme", resource, "recommended", "install", resource, None)
            .unwrap();
    }
    store
        .conn
        .execute(
            "UPDATE drift_events SET timestamp = ?1",
            params![SAME_SECOND],
        )
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE pending_decisions SET created_at = ?1",
            params![SAME_SECOND],
        )
        .unwrap();

    let drift: Vec<String> = store
        .unresolved_drift()
        .unwrap()
        .into_iter()
        .map(|e| e.resource_id)
        .collect();
    assert_eq!(drift, ["newer", "older"], "unresolved_drift");
    let resources = |rows: Vec<PendingDecision>| -> Vec<String> {
        rows.into_iter().map(|d| d.resource).collect()
    };
    assert_eq!(
        resources(store.pending_decisions().unwrap()),
        ["newer", "older"],
        "pending_decisions"
    );
    assert_eq!(
        resources(store.withheld_decisions().unwrap()),
        ["newer", "older"],
        "withheld_decisions"
    );
    assert_eq!(
        resources(store.pending_decisions_for_source("acme").unwrap()),
        ["newer", "older"],
        "pending_decisions_for_source"
    );
}

/// Every `ORDER BY` in `source` whose leading key is a time column
/// (`timestamp`, `*_at`) and that has no second key to break a tie.
fn time_orders_without_a_tiebreak(source: &str) -> (usize, Vec<String>) {
    let flat = source.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut timed = 0;
    let mut offenders = Vec::new();
    for (at, _) in flat.match_indices("ORDER BY ") {
        let clause = &flat[at + "ORDER BY ".len()..];
        let end = clause
            .find(['"', ')'])
            .into_iter()
            .chain(clause.find(" LIMIT"))
            .min()
            .unwrap_or(clause.len());
        let clause = &clause[..end];
        let lead = clause.split(',').next().unwrap_or("").trim();
        let column = lead.split_whitespace().next().unwrap_or("");
        let column = column.rsplit('.').next().unwrap_or(column);
        if column == "timestamp" || column.ends_with("_at") {
            timed += 1;
            if !clause.contains(',') {
                offenders.push(clause.to_string());
            }
        }
    }
    (timed, offenders)
}

/// A listing ordered by a one-second stamp names a second key, so rows written
/// in the same second list in one order on every run. Both SQLite databases
/// are walked: the state store and the device gateway's.
#[test]
fn every_time_ordered_state_listing_breaks_ties() {
    let root = crate::test_helpers::workspace_root();
    let mut timed = 0;
    let mut offenders = Vec::new();
    let files = [
        "crates/cfgd-core/src/state",
        "crates/cfgd-operator/src/gateway/db",
    ]
    .into_iter()
    .flat_map(|dir| crate::test_helpers::rust_sources_under(&root.join(dir)));
    for file in files {
        let (seen, found) =
            time_orders_without_a_tiebreak(&crate::test_helpers::production_slice_of(&file));
        timed += seen;
        offenders.extend(
            found
                .into_iter()
                .map(|c| format!("{}: {c}", file.display())),
        );
    }
    assert!(
        offenders.is_empty(),
        "name a second key after the stamp (`, id DESC`, or `, rowid DESC` for a TEXT id):\n{}",
        offenders.join("\n")
    );
    assert!(timed >= 9, "the walk found {timed} time-ordered listings");
}

#[test]
fn the_tiebreak_scan_reads_the_leading_key_and_its_follower() {
    let fixture = r#"
        "SELECT a FROM t WHERE x ORDER BY created_at DESC"
        "SELECT a FROM t ORDER BY d.timestamp DESC, id DESC LIMIT 1"
        "SELECT a FROM t ORDER BY id DESC"
    "#;
    assert_eq!(
        time_orders_without_a_tiebreak(fixture),
        (2, vec!["created_at DESC".to_string()])
    );
}

/// A machine binds once: the first binding writes the row, a second one made
/// on the same machine keeps it (an explicit unbinding included), and one
/// made on a different machine replaces it (an unbinding included, since a
/// copied store's unbinding belongs to the machine it came from).
#[test]
fn a_host_binding_is_kept_on_its_own_machine_and_replaced_from_another() {
    let store = StateStore::open_in_memory().unwrap();
    let cfg = Path::new("/c/cfgd.yaml");
    assert_eq!(store.host_binding(cfg).unwrap(), None);

    assert_eq!(
        store.bind_host(cfg, "laptop", Some("fp-a")).unwrap(),
        Some("laptop".to_string())
    );
    assert_eq!(
        store.bind_host(cfg, "desktop", Some("fp-a")).unwrap(),
        None,
        "a row made on this machine stands"
    );
    assert_eq!(
        store.host_binding(cfg).unwrap().unwrap().name.as_deref(),
        Some("laptop")
    );

    store.set_host_binding(cfg, None, Some("fp-a")).unwrap();
    assert_eq!(
        store.bind_host(cfg, "laptop", Some("fp-a")).unwrap(),
        None,
        "an explicit unbinding is not replaced by a hostname match"
    );
    let unbound = store.host_binding(cfg).unwrap().unwrap();
    assert_eq!(unbound.name, None);
    assert_eq!(unbound.fingerprint.as_deref(), Some("fp-a"));

    assert_eq!(
        store.bind_host(cfg, "laptop", None).unwrap(),
        None,
        "an unbinding stands for a run that reads no machine ID"
    );
    assert_eq!(store.host_binding(cfg).unwrap().unwrap().name, None);

    assert_eq!(
        store.bind_host(cfg, "desktop", Some("fp-b")).unwrap(),
        Some("desktop".to_string()),
        "an unbinding carrying another machine's ID is replaced"
    );
    let rebound = store.host_binding(cfg).unwrap().unwrap();
    assert_eq!(rebound.name.as_deref(), Some("desktop"));
    assert_eq!(rebound.fingerprint.as_deref(), Some("fp-b"));

    store.set_host_binding(cfg, None, None).unwrap();
    assert_eq!(
        store.bind_host(cfg, "laptop", Some("fp-a")).unwrap(),
        None,
        "an unbinding made with no machine ID stands once the machine has one"
    );
    assert_eq!(store.host_binding(cfg).unwrap().unwrap().name, None);

    store.set_host_binding(cfg, Some("laptop"), None).unwrap();
    assert_eq!(
        store.bind_host(cfg, "desktop", Some("fp-b")).unwrap(),
        None,
        "a binding recorded with no machine ID is kept: the check is skipped"
    );
    store
        .set_host_binding(cfg, Some("laptop"), Some("fp-a"))
        .unwrap();
    assert_eq!(
        store.bind_host(cfg, "desktop", None).unwrap(),
        None,
        "a run that reads no machine ID keeps the standing binding"
    );
    assert_eq!(
        store
            .host_binding(cfg)
            .unwrap()
            .unwrap()
            .fingerprint
            .as_deref(),
        Some("fp-a")
    );

    assert_eq!(
        store.bind_host(cfg, "desktop", Some("fp-b")).unwrap(),
        Some("desktop".to_string()),
        "a binding made on another machine is replaced"
    );
    assert_eq!(
        store.host_binding(Path::new("/c/../c/cfgd.yaml")).unwrap(),
        store.host_binding(cfg).unwrap(),
        "two spellings of one file are one row"
    );
    assert_eq!(
        store.host_binding(Path::new("/other/cfgd.yaml")).unwrap(),
        None
    );

    assert!(store.delete_host_binding(cfg).unwrap());
    assert!(!store.delete_host_binding(cfg).unwrap());
    assert_eq!(store.host_binding(cfg).unwrap(), None);
}

/// Two processes binding the same config at once each hold their own
/// connection to one `state.db`; the upsert is one statement, so exactly one
/// of them writes and the row holds what that one wrote.
#[test]
fn two_connections_binding_at_once_leave_one_row_written_by_one_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STATE_DB_FILENAME);
    StateStore::open(&db).unwrap();
    let cfg = dir.path().join("cfgd.yaml");
    std::fs::write(&cfg, "").unwrap();
    let barrier = std::sync::Barrier::new(2);

    let written: Vec<Option<String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ["laptop", "desktop"]
            .into_iter()
            .map(|name| {
                let (db, cfg, barrier) = (&db, &cfg, &barrier);
                // thread-env-ok: no home or directory lookup; both paths sit in the test's tempdir
                scope.spawn(move || {
                    let store = StateStore::open(db).unwrap();
                    barrier.wait();
                    store.bind_host(cfg, name, Some("fp-a")).unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let winners: Vec<&String> = written.iter().flatten().collect();
    assert_eq!(winners.len(), 1, "exactly one bind writes: {written:?}");
    let store = StateStore::open(&db).unwrap();
    assert_eq!(
        store.host_binding(&cfg).unwrap().unwrap().name.as_ref(),
        Some(winners[0])
    );
}

/// A symlinked `cfgd.yaml` binds once: the CLI handed the link and the daemon
/// handed the resolved path read and write one row.
#[cfg(unix)]
#[test]
fn a_symlinked_config_and_its_target_are_one_binding() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("repo").join("cfgd.yaml");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "").unwrap();
    let link = dir.path().join("cfgd.yaml");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let store = StateStore::open(&dir.path().join(STATE_DB_FILENAME)).unwrap();

    assert_eq!(
        store.bind_host(&link, "laptop", Some("fp-a")).unwrap(),
        Some("laptop".to_string())
    );
    let daemon_path = std::fs::canonicalize(&link).unwrap();
    assert_eq!(
        store
            .bind_host(&daemon_path, "desktop", Some("fp-a"))
            .unwrap(),
        None,
        "the daemon's resolved path finds the row the link wrote"
    );
    assert_eq!(
        store
            .host_binding(&daemon_path)
            .unwrap()
            .unwrap()
            .name
            .as_deref(),
        Some("laptop")
    );
}

/// A migration answer recorded under the lexical key (before the key resolved
/// symlinks) is still found through the symlinked path, and a later answer
/// under the resolved key outranks it.
#[cfg(unix)]
#[test]
fn a_migration_answer_recorded_under_the_lexical_key_is_still_found() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("repo").join("cfgd.yaml");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "").unwrap();
    let link = dir.path().join("cfgd.yaml");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let store = StateStore::open_in_memory().unwrap();
    let offered = vec!["spec.hostProfiles".to_string()];
    assert_ne!(config_row_key(&link), lexical_config_row_key(&link));

    store
        .conn
        .execute(
            "INSERT INTO config_migrations
                 (config_path, api_version, accepted, offered_keys, answered_at)
                 VALUES (?1, ?2, 0, ?3, '2026-01-01T00:00:00Z')",
            params![
                lexical_config_row_key(&link),
                crate::API_VERSION,
                serde_json::to_string(&offered).unwrap()
            ],
        )
        .unwrap();
    assert_eq!(
        store
            .migration_answer(&link, crate::API_VERSION, &offered)
            .unwrap(),
        Some(false)
    );

    store
        .record_migration_answer(&link, crate::API_VERSION, true, &offered)
        .unwrap();
    assert_eq!(
        store
            .migration_answer(&real, crate::API_VERSION, &offered)
            .unwrap(),
        Some(true),
        "the resolved key outranks the lexical one"
    );
}

/// An existing config file keys on its resolved path through any spelling,
/// with no Windows verbatim prefix and no backslash in the key.
#[test]
fn an_existing_config_keys_on_one_forward_slash_path_through_any_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfgd.yaml");
    std::fs::write(&cfg, "").unwrap();
    let key = config_row_key(&cfg);
    assert_eq!(key, config_row_key(&dir.path().join(".").join("cfgd.yaml")));
    assert!(!key.contains('\\'), "{key}");
    assert!(!key.starts_with("//?/"), "{key}");
}

/// A config not written yet keys on what it will key on once it exists, so a
/// row recorded before the file appears (an init that binds first) is found
/// after. On macOS the tempdir sits under the `/var -> /private/var` link.
#[test]
fn a_config_not_written_yet_keys_as_it_will_once_written() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("new").join("cfgd.yaml");
    let before = config_row_key(&cfg);
    let through_dot_dot = config_row_key(&dir.path().join("new/x/../cfgd.yaml"));
    std::fs::create_dir(dir.path().join("new")).unwrap();
    std::fs::write(&cfg, "").unwrap();
    assert_eq!(before, config_row_key(&cfg));
    assert_eq!(through_dot_dot, before);
    assert!(!before.contains('\\'), "{before}");
}

/// A config not written yet under a symlinked directory keys on the
/// directory's target, as it does once the file exists.
#[cfg(unix)]
#[test]
fn a_config_not_written_yet_under_a_symlinked_directory_keys_on_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).unwrap();
    let linked_dir = dir.path().join("linked");
    std::os::unix::fs::symlink(&real_dir, &linked_dir).unwrap();
    let through_link = linked_dir.join("cfgd.yaml");

    let before = config_row_key(&through_link);
    assert_ne!(before, lexical_config_row_key(&through_link));
    std::fs::write(real_dir.join("cfgd.yaml"), "").unwrap();
    assert_eq!(before, config_row_key(&through_link));
    assert_eq!(before, config_row_key(&real_dir.join("cfgd.yaml")));
}

/// A `..` after a symlinked directory steps up from the link's target, as the
/// kernel does, so a config not written yet keys where the file lands.
#[cfg(unix)]
#[test]
fn a_config_not_written_yet_after_a_dot_dot_through_a_symlink_keys_where_it_lands() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir_all(real.join("sub")).unwrap();
    std::os::unix::fs::symlink(real.join("sub"), dir.path().join("linked")).unwrap();
    let spelled = dir.path().join("linked/../cfgd.yaml");

    let before = config_row_key(&spelled);
    std::fs::write(real.join("cfgd.yaml"), "").unwrap();
    assert_eq!(before, config_row_key(&spelled));
    assert_eq!(before, config_row_key(&real.join("cfgd.yaml")));
}

/// On Windows a path as a CLI hands it over, the verbatim form
/// `canonicalize` returns, and a spelling in another letter case are one key,
/// for a file that exists and for one not written yet.
#[cfg(windows)]
#[test]
fn a_cli_spelling_and_the_verbatim_form_are_one_key_on_windows() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["cfgd.yaml", "missing.yaml"] {
        let cli = dir.path().join(name);
        if name == "cfgd.yaml" {
            std::fs::write(&cli, "").unwrap();
        }
        let verbatim = std::path::PathBuf::from(format!(r"\\?\{}", cli.display()));
        let upper =
            std::path::PathBuf::from(dir.path().display().to_string().to_uppercase()).join(name);
        let key = config_row_key(&cli);
        assert_eq!(key, config_row_key(&verbatim), "{name}");
        assert_eq!(key, config_row_key(&upper), "{name}");
        assert!(!key.starts_with("//?/") && !key.contains('\\'), "{key}");
    }
}

/// The read path creates nothing: no `state.db` reads as no row and stays
/// absent, a store rewound below the `host_binding` migration reads as no row
/// and gains no table, and a file that is not a database is unreadable.
#[test]
fn reading_a_host_binding_creates_no_store_and_no_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STATE_DB_FILENAME);
    let cfg = dir.path().join("cfgd.yaml");
    std::fs::write(&cfg, "").unwrap();

    assert_eq!(read_host_binding(&db, &cfg), HostBindingLookup::NoRow);
    assert!(!db.exists(), "a read created state.db");

    {
        let store = StateStore::open(&db).unwrap();
        store.bind_host(&cfg, "laptop", Some("fp-a")).unwrap();
    }
    match read_host_binding(&db, &cfg) {
        HostBindingLookup::Bound(binding) => assert_eq!(binding.name.as_deref(), Some("laptop")),
        other => panic!("expected the binding, got {other:?}"),
    }

    {
        let store = StateStore::open(&db).unwrap();
        store.conn.execute_batch("DROP TABLE host_binding").unwrap();
        rewind_schema_version(&store, 31);
    }
    assert_eq!(read_host_binding(&db, &cfg), HostBindingLookup::NoRow);
    let store = StateStore::open_read_only(&db).unwrap();
    assert!(!store.schema_is_current().unwrap());
    let tables: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'host_binding'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0, "a read created the host_binding table");
    drop(store);

    let garbage = dir.path().join("garbage.db");
    std::fs::write(&garbage, "not a database").unwrap();
    assert!(matches!(
        read_host_binding(&garbage, &cfg),
        HostBindingLookup::Unreadable(_)
    ));
}
