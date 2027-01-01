use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};

use crate::Scope;
use crate::errors::{Result, StateError};

mod applies;
mod backup_runs;
mod backups;
mod bootstrap;
mod compliance;
mod config_migrations;
mod decisions;
mod delivery_limits;
pub(crate) use delivery_limits::Delivery;
pub use delivery_limits::DeliveryChecks;
mod drift;
mod host_binding;
pub use host_binding::{HostBinding, HostBindingLookup, read_host_binding};
mod journal;
mod managed;
pub(crate) use managed::recorded_under_any;
pub use managed::{HashRefresh, package_resource_id, split_package_resource_id};
mod modules;
mod owner_only;
pub use owner_only::{check_dir_writable, create_state_dir, store_exists, take_exposed_stores};
mod package_prefix;
mod pending_config;
mod sources;
mod types;
mod written_files;
pub use written_files::WrittenRecord;

pub use decisions::RESOLUTION_AUTO_ACCEPTED;
pub use pending_config::{
    PENDING_CONFIG_FILENAME, clear_pending_server_config, load_pending_server_config,
    save_pending_server_config,
};
pub use sources::ConfigSourceUpsert;
pub use types::{
    ApplyRecord, ApplyStatus, ApplySummary, BackupRunDraft, BackupRunRecord, BackupRunStatus,
    ComplianceHistoryRow, ConfigSourceRecord, DriftEvent, DriftVerdict, ENV_SESSION_RESOURCE_ID,
    FileBackupRecord, JournalEntry, MODULE_STATUS_ERROR, MODULE_STATUS_INSTALLED, ManagedResource,
    ModuleFileRecord, ModuleStateRecord, PendingDecision, SOURCE_STATUS_ACTIVE,
    SOURCE_STATUS_ERROR, SourceConfigHash, SourceConflictRecord, backup_run_status_display,
    module_listing_display, module_status_display, source_status_display,
};

/// Canonical state DB filename. The single source of truth so the default and
/// explicit-`--state-dir`/`CFGD_STATE_DIR` paths can never diverge onto sibling
/// files (the divergence silently read an empty DB and reported "no history").
pub const STATE_DB_FILENAME: &str = "state.db";

/// Filename in the state directory recording that the user chose to keep
/// `~/.config` on the macOS config-location prompt.
pub const MACOS_CONFIG_PINNED_SENTINEL: &str = "macos-config-pinned";

/// The identity every store held in memory carries. A plan recorded under it
/// was derived on a machine with no `state.db`, so it replays against any store
/// that has recorded no apply since.
pub const MEMORY_STORE_ID: &str = "00000000-0000-0000-0000-000000000000";

/// How long a state store connection waits on another process's lock before
/// a statement fails with `database is locked`.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The debug event a connection logs when another connection's write lock
/// stops it switching the database to WAL, just before it waits for that lock.
pub const WAL_LOCK_WAIT: &str =
    "another connection holds the write lock; waiting for it to switch the database to WAL";

/// The SQLite URI opening `path` with the query `query`: absolute, folded to
/// `/`, with the three characters a URI path cannot carry bare
/// percent-encoded.
fn sqlite_uri(path: &Path, query: &str) -> String {
    let url = crate::to_file_url(crate::absolutize_path(path));
    let encoded = url
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    format!("{encoded}?{query}")
}

/// Set `conn`'s busy timeout and switch its database to WAL journaling,
/// waiting out another connection's write lock the way every other statement
/// on `conn` does. A lock held past `busy_timeout` fails with `SQLITE_BUSY`,
/// as any statement would.
pub fn enable_wal(conn: &Connection, busy_timeout: Duration) -> rusqlite::Result<()> {
    conn.busy_timeout(busy_timeout)?;
    switch_to_wal(conn)
}

/// Switch `conn`'s database to WAL, waiting through whatever busy handler
/// `conn` carries.
///
/// `PRAGMA journal_mode=WAL` on a database still in rollback mode reads the
/// header and then upgrades to a write lock, and SQLite never runs the busy
/// handler for a read-to-write upgrade: a second process creating the same
/// fresh database gets `SQLITE_BUSY` at once, whatever the timeout says. On
/// that error this waits for the write lock through `BEGIN IMMEDIATE`, which
/// starts from no transaction and so does run the busy handler, releases it,
/// and asks again. The other writer has usually converted the file by then,
/// and the second ask finds WAL already set and writes nothing.
fn switch_to_wal(conn: &Connection) -> rusqlite::Result<()> {
    loop {
        match conn.execute_batch("PRAGMA journal_mode=WAL;") {
            Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                tracing::debug!("{WAL_LOCK_WAIT}");
                conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")?;
            }
            done => return done,
        }
    }
}

const MIGRATIONS: &[&str] = &[
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS applies (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        timestamp TEXT NOT NULL,
        profile TEXT NOT NULL,
        plan_hash TEXT NOT NULL,
        status TEXT NOT NULL,
        summary TEXT
    );

    CREATE TABLE IF NOT EXISTS drift_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        timestamp TEXT NOT NULL,
        resource_type TEXT NOT NULL,
        resource_id TEXT NOT NULL,
        expected TEXT,
        actual TEXT,
        source TEXT NOT NULL DEFAULT 'local',
        resolved_by INTEGER,
        FOREIGN KEY (resolved_by) REFERENCES applies(id)
    );

    CREATE TABLE IF NOT EXISTS managed_resources (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        resource_type TEXT NOT NULL,
        resource_id TEXT NOT NULL,
        source TEXT NOT NULL DEFAULT 'local',
        last_hash TEXT,
        last_applied INTEGER,
        UNIQUE(resource_type, resource_id),
        FOREIGN KEY (last_applied) REFERENCES applies(id)
    );

    CREATE TABLE IF NOT EXISTS config_sources (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE,
        origin_url TEXT NOT NULL,
        origin_branch TEXT NOT NULL DEFAULT 'main',
        last_fetched TEXT,
        last_commit TEXT,
        source_version TEXT,
        pinned_version TEXT,
        status TEXT NOT NULL DEFAULT 'active'
    );

    CREATE TABLE IF NOT EXISTS source_applies (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        source_id INTEGER NOT NULL,
        apply_id INTEGER NOT NULL,
        source_commit TEXT NOT NULL,
        FOREIGN KEY (source_id) REFERENCES config_sources(id) ON DELETE CASCADE,
        FOREIGN KEY (apply_id) REFERENCES applies(id)
    );

    CREATE TABLE IF NOT EXISTS source_conflicts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        timestamp TEXT NOT NULL,
        source_name TEXT NOT NULL,
        resource_type TEXT NOT NULL,
        resource_id TEXT NOT NULL,
        resolution TEXT NOT NULL,
        detail TEXT
    );

    CREATE TABLE IF NOT EXISTS pending_decisions (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        source      TEXT NOT NULL,
        resource    TEXT NOT NULL,
        tier        TEXT NOT NULL,
        action      TEXT NOT NULL,
        summary     TEXT NOT NULL,
        created_at  TEXT NOT NULL,
        resolved_at TEXT,
        resolution  TEXT
    );

    CREATE UNIQUE INDEX IF NOT EXISTS idx_pending_decisions_source_resource
        ON pending_decisions (source, resource)
        WHERE resolved_at IS NULL;

    CREATE TABLE IF NOT EXISTS source_config_hashes (
        source      TEXT PRIMARY KEY,
        config_hash TEXT NOT NULL,
        merged_at   TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS module_state (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        module_name     TEXT NOT NULL UNIQUE,
        installed_at    TEXT NOT NULL,
        last_applied    INTEGER,
        packages_hash   TEXT NOT NULL,
        files_hash      TEXT NOT NULL,
        git_sources     TEXT,
        status          TEXT NOT NULL DEFAULT 'installed',
        FOREIGN KEY (last_applied) REFERENCES applies(id)
    );

    CREATE TABLE IF NOT EXISTS schema_version (
        version INTEGER NOT NULL
    );

    INSERT INTO schema_version (version) VALUES (0);",
    // Migration 2: File safety — backup store, transaction journal, module file manifest
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS file_backups (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        apply_id        INTEGER NOT NULL,
        file_path       TEXT NOT NULL,
        content_hash    TEXT NOT NULL,
        content         BLOB NOT NULL,
        permissions     INTEGER,
        was_symlink     INTEGER NOT NULL DEFAULT 0,
        symlink_target  TEXT,
        oversized       INTEGER NOT NULL DEFAULT 0,
        backed_up_at    TEXT NOT NULL,
        FOREIGN KEY (apply_id) REFERENCES applies(id)
    );

    CREATE INDEX IF NOT EXISTS idx_file_backups_apply ON file_backups (apply_id);
    CREATE INDEX IF NOT EXISTS idx_file_backups_path ON file_backups (file_path);

    CREATE TABLE IF NOT EXISTS apply_journal (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        apply_id        INTEGER NOT NULL,
        action_index    INTEGER NOT NULL,
        phase           TEXT NOT NULL,
        action_type     TEXT NOT NULL,
        resource_id     TEXT NOT NULL,
        pre_state       TEXT,
        post_state      TEXT,
        status          TEXT NOT NULL DEFAULT 'pending',
        error           TEXT,
        started_at      TEXT NOT NULL,
        completed_at    TEXT,
        FOREIGN KEY (apply_id) REFERENCES applies(id)
    );

    CREATE INDEX IF NOT EXISTS idx_apply_journal_apply ON apply_journal (apply_id);

    CREATE TABLE IF NOT EXISTS module_file_manifest (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        module_name     TEXT NOT NULL,
        file_path       TEXT NOT NULL,
        content_hash    TEXT NOT NULL,
        strategy        TEXT NOT NULL,
        last_applied    INTEGER,
        UNIQUE(module_name, file_path),
        FOREIGN KEY (last_applied) REFERENCES applies(id)
    );

    CREATE INDEX IF NOT EXISTS idx_module_file_manifest_module ON module_file_manifest (module_name);",
    // Migration 3: Script output capture — store stdout/stderr from script actions
    "ALTER TABLE apply_journal ADD COLUMN script_output TEXT;",
    // Migration 4: Compliance snapshots — periodic machine state snapshots
    "CREATE TABLE IF NOT EXISTS compliance_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        timestamp TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        snapshot_json TEXT NOT NULL,
        summary_compliant INTEGER NOT NULL,
        summary_warning INTEGER NOT NULL,
        summary_violation INTEGER NOT NULL
    );",
    // Migration 5: persist the scripted uninstall command alongside each package
    // tracking row, so a custom/scripted manager's packages can still be pruned
    // after its definition leaves the config (the script vanishes with it).
    "ALTER TABLE managed_resources ADD COLUMN uninstall_cmd TEXT;",
    // Migration 6: source_applies.source_id gains ON DELETE CASCADE. An apply
    // records a source_applies row referencing config_sources(id); the bare
    // DELETE on config_sources then violated the foreign key (foreign_keys=ON),
    // so `source remove`/`source replace` failed after any apply — and the
    // cfgd.yaml mutation had already landed, leaving config and state out of
    // sync. SQLite cannot ALTER a constraint, so rebuild the child table (no
    // other table references source_applies, so the drop/rename is safe inside
    // the migration transaction; copied rows keep valid source_id references).
    "CREATE TABLE source_applies_new (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        source_id INTEGER NOT NULL,
        apply_id INTEGER NOT NULL,
        source_commit TEXT NOT NULL,
        FOREIGN KEY (source_id) REFERENCES config_sources(id) ON DELETE CASCADE,
        FOREIGN KEY (apply_id) REFERENCES applies(id)
    );
    INSERT INTO source_applies_new (id, source_id, apply_id, source_commit)
        SELECT id, source_id, apply_id, source_commit FROM source_applies;
    DROP TABLE source_applies;
    ALTER TABLE source_applies_new RENAME TO source_applies;",
    // Migration 7: daemon-snapshot drift resolution. `resolved_by` is a foreign
    // key into applies(id), so it cannot mark a row resolved when no apply ran
    // (the no-drift / healed-complement reconcile snapshots). A nullable
    // timestamp column — mirroring pending_decisions.resolved_at — carries that
    // marker without a synthetic apply row. "resolved" is now
    // `resolved_by IS NOT NULL OR resolved_at IS NOT NULL`.
    "ALTER TABLE drift_events ADD COLUMN resolved_at TEXT;",
    // Migration 8: durably record whether a file existed at backup time. A
    // pre-action backup of a CREATE action records existed=0 (an absent
    // marker); rollback then removes such files instead of restoring stale
    // content. DEFAULT 1 keeps every legacy row at today's content-restore
    // behavior.
    "ALTER TABLE file_backups ADD COLUMN existed INTEGER NOT NULL DEFAULT 1;",
    // Migration 9: drop managed_resources bookkeeping rows whose resource_id
    // shape changed. Four id derivations were corrected at once:
    //   - `Running script: {body}` and `system:{cfg}.{key} ({cur} → {des})`
    //     were split by a blind `splitn(3, ':')`, which truncated any body or
    //     value holding its own colon (URLs, `sed`/`awk` programs, PATH values).
    //   - `module:{name}:{verb}` dropped the module NAME, and
    //     `package:{manager}:{verb}` the MANAGER, so every module — and every
    //     manager's bootstrap/skip — collapsed onto one
    //     UNIQUE(resource_type, resource_id) row.
    //   - `secret:{decrypt,resolve}:…` keys were built with the native path
    //     separator, so a Windows-written key never matched its POSIX form.
    // Nothing sweeps managed_resources on observation (the only DELETE is
    // package-scoped), so a row written under an old id would linger in
    // `cfgd status` forever. These rows are pure bookkeeping — the next apply
    // re-derives them — and carry no uninstall_cmd, which only
    // `upsert_package_resource` ever writes, so deleting them loses nothing.
    // The package clause is scoped to the two collapsed ids rather than the
    // type: real package rows are keyed `{manager}/{package}` and DO carry an
    // uninstall_cmd that cannot be re-derived once its manager leaves config.
    "DELETE FROM managed_resources
        WHERE resource_type IN ('Running script', 'system', 'module', 'secret')
           OR (resource_type = 'package' AND resource_id IN ('bootstrap', 'skip'));",
    // Migration 10: fold the persisted file-path keys to `/`. Every writer of
    // `file_backups.file_path` and `module_file_manifest.file_path` now uses
    // `to_posix_fs_key`, so a Windows row written with the native separator
    // would no longer join: the manifest drives `displaced_backup_for_path`, and a
    // mismatch there makes module removal DELETE a file it should have
    // RESTORED. These rows are normalized rather than dropped — unlike the
    // managed_resources bookkeeping above, `file_backups` holds the only copy
    // of pre-overwrite content and the manifest is the only record of what a
    // module deployed, so a DELETE would forfeit rollback.
    // `UPDATE OR REPLACE` because the manifest's UNIQUE(module_name, file_path)
    // is reachable, if barely: a module that declared both `C:\dir\f` and
    // `C:/dir/f` folds two historical rows onto one key. REPLACE keeps the row
    // being folded and drops the twin, which is safe because both name the same
    // file and the only column production reads from this table is file_path.
    // Scoped to Windows-rooted shapes on purpose. A backslash is a legal
    // filename character on unix, so folding `/home/u/od\d.conf` would re-point
    // the row at a different file — which is also why the writers fold on
    // Windows only. These columns hold absolute paths, so a unix row can never
    // begin `X:/`, `X:\`, or `\\`, and the three patterns between them catch
    // every Windows row including one authored with mixed separators.
    // SQLite gives LIKE no escape character, so `\` here is a literal.
    r"UPDATE file_backups
         SET file_path = REPLACE(file_path, '\', '/')
       WHERE file_path LIKE '_:\%' OR file_path LIKE '_:/%' OR file_path LIKE '\\%';

      UPDATE OR REPLACE module_file_manifest
         SET file_path = REPLACE(file_path, '\', '/')
       WHERE file_path LIKE '_:\%' OR file_path LIKE '_:/%' OR file_path LIKE '\\%';",
    // Migration 11: remember which package managers cfgd itself bootstrapped and
    // the PATH directories each contributed. `PackageManager::path_dirs()` is a
    // live probe of the machine — npm's creates a global prefix directory, and
    // brew's answer flips with what already exists on disk — so it is accurate
    // only in the instant after a successful bootstrap, and calling it from a
    // read-only path would mutate the user's home. The recorded answer is what
    // planning and verification read instead. `path_dirs` holds a JSON array
    // because the order is load-bearing: the generated shell file is hashed and
    // compared on every reconcile tick.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS bootstrapped_managers (
        manager         TEXT PRIMARY KEY,
        path_dirs       TEXT NOT NULL,
        bootstrapped_at TEXT NOT NULL
    );",
    // Migration 12: persist the resolved global-install prefix a package
    // manager is actually using. `bootstrapped_managers` only gets a row when
    // cfgd itself installs the manager; most machines already have npm
    // present, so nothing ever writes one for it, and every install/uninstall
    // /update/list call re-derives a prefix from live-fallible inputs
    // (elevation, a write-probe, the project-local `.npmrc` npm itself
    // consults). A later run can legitimately re-derive a DIFFERENT prefix
    // than the one packages were actually installed under, making them
    // invisible to `installed_packages()` — the prefix must be decided once
    // and reused by every subsequent operation, not re-negotiated on each one.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS package_manager_prefixes (
        manager     TEXT PRIMARY KEY,
        prefix      TEXT NOT NULL,
        is_fallback INTEGER NOT NULL,
        resolved_at TEXT NOT NULL
    );",
    // Migration 13: declarative backup runs (`spec.backups[]`). Distinct from
    // `file_backups`: that table stores pre-overwrite content inline for
    // rollback, while a backup run is an out-of-band snapshot whose payload
    // lives on the filesystem. `destination_path`/`size_bytes` are NULL when a
    // run produced no artifact (a pre-hook or copy failure), which is also the
    // predicate retention pruning uses to find deletable snapshots. Appended
    // after the migrations that shipped on master before it: the runner is
    // positional, so an element inserted mid-array is silently skipped by any
    // database already past that index.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS backup_runs (
        id                INTEGER PRIMARY KEY AUTOINCREMENT,
        name              TEXT NOT NULL,
        source            TEXT NOT NULL,
        destination_path  TEXT,
        size_bytes        INTEGER,
        status            TEXT NOT NULL,
        error             TEXT,
        started_at        TEXT NOT NULL,
        finished_at       TEXT NOT NULL
    );

    CREATE INDEX IF NOT EXISTS idx_backup_runs_name ON backup_runs (name);",
    // Migration 14: undouble the configurator name in persisted `system` ids.
    // Six configurators prefixed their OWN name into `SystemDrift::key` while
    // the reconciler composes `system:<configurator>.<key>` around it, so every
    // id they wrote carried the name twice (`sshKeys.sshKeys.default.exists`).
    // The id is what drift resolution, `resolve_drift_not_in` and the status
    // view match on, so leaving the old rows behind would strand each one as a
    // permanently-unresolved drift event beside its corrected twin.
    // Rewritten rather than deleted: unlike migration 9's shape change, the row
    // still names a resource cfgd manages, and `drift_events` carries the
    // observation history that a DELETE would forfeit.
    // The SET drops the first dot-segment — exactly the duplicated name —
    // instead of REPLACE, which would also rewrite a repeat later in the key.
    // GLOB, not LIKE: LIKE is ASCII-case-insensitive in SQLite, and these
    // prefixes are the configurators' exact-case names.
    // `UPDATE OR REPLACE` on managed_resources guards UNIQUE(resource_type,
    // resource_id), which the ordering argues is unreachable: `StateStore::open`
    // migrates before any write, so a corrected row cannot be written into a
    // store still below version 14, and the positional gate never replays this
    // once it is past. It stays because plain UPDATE would abort — and roll back
    // — the whole migration on a store whose schema_version was hand-edited or
    // restored from a partial backup, bricking every later open. The row REPLACE
    // drops is the corrected twin of the one being rewritten; both name the same
    // resource and the next apply re-derives it.
    // `compliance_snapshots` is included because `compliance diff` matches two
    // snapshots on each check's `key`, so an un-rewritten snapshot would report
    // every affected check as removed-and-re-added across the fix. Only the
    // identifier moves; status/value/detail — the observation itself — are
    // untouched. The anchor is `"key":"` with no spaces because
    // `store_compliance_snapshot` serializes compactly, and serde escapes an
    // embedded quote as `\"`, so the literal can only match a real member name;
    // `ComplianceCheck.key` is the only member named `key` in the snapshot.
    // This arm alone is not scoped by category, unlike the three `system` id
    // rewrites: the substitution is per-substring rather than per-check, so a
    // category predicate would not narrow it. Nothing else builds a check `key`
    // as `<configurator>.<drift key>`, which is what makes the six anchors safe.
    // The final statement re-derives `content_hash` through the write path's own
    // `snapshot_json_content_hash`, so a migrated row carries exactly the digest
    // a fresh write of the same content would produce. Every row is rehashed,
    // not just the rewritten ones: rows written before that derivation was
    // unified hashed a different serialization — and hashed the collection
    // timestamp, which the digest now excludes — so they hold a value the write
    // path can never mint again, and the sole consumer
    // (`latest_compliance_hash`, a change detector) reads it against a
    // freshly-derived one.
    r#"UPDATE OR REPLACE managed_resources
          SET resource_id = substr(resource_id, instr(resource_id, '.') + 1)
        WHERE resource_type = 'system'
          AND (resource_id GLOB 'sshKeys.sshKeys.*'
            OR resource_id GLOB 'gpgKeys.gpgKeys.*'
            OR resource_id GLOB 'seccomp.seccomp.*'
            OR resource_id GLOB 'apparmor.apparmor.*'
            OR resource_id GLOB 'containerd.containerd.*'
            OR resource_id GLOB 'kubelet.kubelet.*');

      UPDATE drift_events
          SET resource_id = substr(resource_id, instr(resource_id, '.') + 1)
        WHERE resource_type = 'system'
          AND (resource_id GLOB 'sshKeys.sshKeys.*'
            OR resource_id GLOB 'gpgKeys.gpgKeys.*'
            OR resource_id GLOB 'seccomp.seccomp.*'
            OR resource_id GLOB 'apparmor.apparmor.*'
            OR resource_id GLOB 'containerd.containerd.*'
            OR resource_id GLOB 'kubelet.kubelet.*');

      UPDATE apply_journal
          SET resource_id = substr(resource_id, instr(resource_id, '.') + 1)
        WHERE action_type = 'system'
          AND (resource_id GLOB 'sshKeys.sshKeys.*'
            OR resource_id GLOB 'gpgKeys.gpgKeys.*'
            OR resource_id GLOB 'seccomp.seccomp.*'
            OR resource_id GLOB 'apparmor.apparmor.*'
            OR resource_id GLOB 'containerd.containerd.*'
            OR resource_id GLOB 'kubelet.kubelet.*');

      UPDATE compliance_snapshots
          SET snapshot_json = REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(
                snapshot_json,
                '"key":"sshKeys.sshKeys.',       '"key":"sshKeys.'),
                '"key":"gpgKeys.gpgKeys.',       '"key":"gpgKeys.'),
                '"key":"seccomp.seccomp.',       '"key":"seccomp.'),
                '"key":"apparmor.apparmor.',     '"key":"apparmor.'),
                '"key":"containerd.containerd.', '"key":"containerd.'),
                '"key":"kubelet.kubelet.',       '"key":"kubelet.')
        WHERE snapshot_json GLOB '*"key":"sshKeys.sshKeys.*'
           OR snapshot_json GLOB '*"key":"gpgKeys.gpgKeys.*'
           OR snapshot_json GLOB '*"key":"seccomp.seccomp.*'
           OR snapshot_json GLOB '*"key":"apparmor.apparmor.*'
           OR snapshot_json GLOB '*"key":"containerd.containerd.*'
           OR snapshot_json GLOB '*"key":"kubelet.kubelet.*';

      UPDATE compliance_snapshots
          SET content_hash = cfgd_compliance_content_hash(snapshot_json, content_hash);"#,
    // `action_index` is where an action sits in the run's plan; once package
    // work runs in per-manager lanes that stops being the order the actions
    // finished in, and the order they finished in stops being recoverable from
    // the schema at all. The backfill is exact rather than a guess: every
    // historical apply was sequential, so completion order WAS plan order.
    // A reporting and forensics column — the restore reads `file_backups`,
    // never the journal.
    "ALTER TABLE apply_journal ADD COLUMN completion_index INTEGER;
     UPDATE apply_journal SET completion_index = action_index;",
    // Migration 15: a single-row record of the last time this machine was
    // actually SCANNED for drift (a live `diff`/`verify`/`status --scan` pass,
    // or a daemon reconcile tick) — distinct from `drift_events`, which holds
    // rows only while something is actively drifting and goes empty on a
    // clean host. Without this a clean host has no signal at all for whether
    // its recorded-state `status` dashboard reflects a check from five
    // seconds ago or five weeks ago. `id = 1` pins it to one row: there is
    // exactly one "last scan" per machine, and an UPSERT keyed on that fixed
    // id is simpler than a MAX(timestamp) query over a growing table.
    "CREATE TABLE IF NOT EXISTS last_scan (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        timestamp TEXT NOT NULL
    );",
    // Migration 16: a column no longer read. It once told a restore's safety
    // copy apart from a run of the unit, back when the copy was stored as one
    // of the unit's snapshots; the copy now lives beside the source as a
    // `.cfgd-backup` sidecar and writes no row at all. A legacy `safety` row
    // still names a payload inside the unit's destination, and reads as the
    // ordinary snapshot it physically is. Migrations are append-only, so the
    // column stays.
    "ALTER TABLE backup_runs ADD COLUMN kind TEXT NOT NULL DEFAULT 'run';",
    // Migration 17: what the source declared for the item this row asks
    // about. Without it the only change signal was a hash over the source's
    // whole delivered set, which re-asked every answered item whenever an
    // unrelated item joined the set, and never re-asked an item whose own
    // declared value changed while the set stood still. NULL is "not
    // fingerprinted yet" and is deliberately not backfilled: the classifier
    // stamps the current fingerprint onto such a row without asking, so an
    // answer given before this column existed survives the upgrade.
    "ALTER TABLE pending_decisions ADD COLUMN content_hash TEXT;",
    // Migration 18: whether the commit a source was last fetched at carried a
    // signature cfgd would accept. Verification already asked the question on
    // every load, but only ever as a gate — nothing recorded the answer, so
    // `source list` could not tell an operator which of their sources are
    // signed without re-running git against every checkout. NULL is "not
    // known" (never fetched since this column existed, or a checkout cfgd
    // could not read) and is deliberately not backfilled to 0: an unsigned
    // source and an unreadable one are different facts.
    "ALTER TABLE config_sources ADD COLUMN last_commit_signed INTEGER;",
    // Migration 19: the per-file breakdown behind `last_hash` for a link-deployed
    // row, one `<path>:<sha256>` per line. `last_hash` is one aggregate over
    // every file a row stands for, so it can say THAT something moved but never
    // HOW MUCH: a one-line edit under a 52-file module tree read as 52 files
    // refreshed. NULL is "no breakdown recorded yet" and is backfilled silently
    // by the first refresh that sees the row; a refresh that finds no prior
    // breakdown reports no count rather than the row's coverage.
    "ALTER TABLE managed_resources ADD COLUMN file_hashes TEXT;",
    // Migration 20, two halves of one drift-identity settlement. The index:
    // `record_drift` is an UPDATE-then-SELECT per recorded row over a table
    // that only grows, and it, the per-key resolvers and the set-based
    // resolvers' row-value `IN` all seek this index; only the complement
    // (`NOT IN`) resolver still examines every unresolved row, which is
    // inherent to a complement. The retype: the daemon once recorded a
    // failed provision as `('manager', 'provision:<name>')` while the CLI's
    // live check mints `('package', 'provision:<name>')` — two spellings of
    // one finding, and nothing on a CLI-only host resolves the `manager`
    // one. A legacy row with a standing `package` twin is the duplicate and
    // resolves; one without a twin is the only record of the finding and is
    // retyped so the live check and the apply can settle it. Resolved rows
    // keep their recorded type — history describes what was written.
    "CREATE INDEX IF NOT EXISTS idx_drift_events_resource
         ON drift_events (resource_type, resource_id);

     UPDATE drift_events
         SET resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
       WHERE resource_type = 'manager'
         AND resource_id GLOB 'provision:*'
         AND resolved_by IS NULL AND resolved_at IS NULL
         AND EXISTS (SELECT 1 FROM drift_events p
                      WHERE p.resource_type = 'package'
                        AND p.resource_id = drift_events.resource_id
                        AND p.resolved_by IS NULL AND p.resolved_at IS NULL);

     UPDATE drift_events
         SET resource_type = 'package'
       WHERE resource_type = 'manager'
         AND resource_id GLOB 'provision:*'
         AND resolved_by IS NULL AND resolved_at IS NULL;",
    // Migration 21: migration 20's sweep for the `refuse:` twin the daemon
    // recorded beside every failed provision cascade. A separate entry rather
    // than a widened 20 because stores already sit at schema_version 21 —
    // 20's provision-only form ran there, and the runner never revisits an
    // entry a store's version says is done, so an edit to 20 would strand
    // those stores' `refuse:` rows forever. Both predicates repeat so a store
    // that skipped 20's sweep entirely is still settled whole; on one that
    // ran it, the `provision:` half matches nothing. Same order for the same
    // reason: resolve the twinned rows first, then retype the lone ones.
    "UPDATE drift_events
         SET resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
       WHERE resource_type = 'manager'
         AND (resource_id GLOB 'provision:*' OR resource_id GLOB 'refuse:*')
         AND resolved_by IS NULL AND resolved_at IS NULL
         AND EXISTS (SELECT 1 FROM drift_events p
                      WHERE p.resource_type = 'package'
                        AND p.resource_id = drift_events.resource_id
                        AND p.resolved_by IS NULL AND p.resolved_at IS NULL);

     UPDATE drift_events
         SET resource_type = 'package'
       WHERE resource_type = 'manager'
         AND (resource_id GLOB 'provision:*' OR resource_id GLOB 'refuse:*')
         AND resolved_by IS NULL AND resolved_at IS NULL;",
    // Migration 22: the `file` tracking rows a permissions fix wrote under the
    // old id. `file:chmod:<mode>:<target>` dropped only its verb, so the mode
    // stayed glued to the path and every `SetPermissions` apply recorded
    // `0o600:/etc/config.yaml`. The parse now yields the bare target, and
    // nothing sweeps `managed_resources` on observation (see this module's
    // schema notes), so the old rows would sit in `cfgd status` forever
    // beside their corrected twins. Deleting them is safe by migration 9's
    // reasoning: a file row is bookkeeping the next apply re-derives, and it
    // carries no `uninstall_cmd` for anything to act on.
    "DELETE FROM managed_resources
       WHERE resource_type = 'file' AND resource_id GLOB '0o[0-7]*:*';",
    // Migration 23: the `system` drift rows a daemon tick recorded under the
    // action grammar's own `<configurator>:<key>`, where every other producer
    // and every resolver spells `<configurator>.<key>`. Nothing matched them,
    // so an apply that converged the setting left the row standing and the CLI
    // scan kept it by design — on a host whose daemon has since stopped, no
    // surface could ever resolve it. Same order and same reasoning as
    // migrations 20/21: a row whose dot-spelled twin already stands is the
    // duplicate and resolves, a lone one is respelled onto the grammar its
    // healers match. Split on the FIRST colon and only where nothing before it
    // is a dot: no registered configurator name carries either character,
    // while a KEY carries both (`windowsRegistry.HKCU:\Software\...`), so an
    // id already dot-spelled is left exactly as it is. Resolved rows keep
    // their recorded id — history describes what was written.
    "UPDATE drift_events
         SET resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
       WHERE resource_type = 'system'
         AND instr(resource_id, ':') > 1
         AND instr(substr(resource_id, 1, instr(resource_id, ':') - 1), '.') = 0
         AND resolved_by IS NULL AND resolved_at IS NULL
         AND EXISTS (SELECT 1 FROM drift_events p
                      WHERE p.resource_type = 'system'
                        AND p.resource_id =
                            substr(drift_events.resource_id, 1,
                                   instr(drift_events.resource_id, ':') - 1)
                            || '.'
                            || substr(drift_events.resource_id,
                                      instr(drift_events.resource_id, ':') + 1)
                        AND p.resolved_by IS NULL AND p.resolved_at IS NULL);

     UPDATE drift_events
         SET resource_id = substr(resource_id, 1, instr(resource_id, ':') - 1)
                           || '.'
                           || substr(resource_id, instr(resource_id, ':') + 1)
       WHERE resource_type = 'system'
         AND instr(resource_id, ':') > 1
         AND instr(substr(resource_id, 1, instr(resource_id, ':') - 1), '.') = 0
         AND resolved_by IS NULL AND resolved_at IS NULL;",
    // Migration 24: the `module` rows a pre-fix daemon tick recorded for a
    // module it skipped WHOLE (a platform gate, an encryption backend this
    // host cannot read). Nothing under such a module was ever probed, so the
    // row stood for no finding; it is minted by no producer now, healed by no
    // apply, and re-found by no CLI check — `<name>:skip` names no file — so
    // on an upgraded host it would stand forever and hold every `--exit-code`
    // surface at 5 with no command able to clear it. Resolving it is safe by
    // migration 23's reasoning, and deleting its tracking row by migration
    // 9's: a module row is bookkeeping the next apply re-derives, carrying no
    // `uninstall_cmd` for anything to act on.
    //
    // The predicate is `module_row_facet`'s, spelled in SQL: that reader judges
    // the FIRST separator, so only `<name>:skip` with no earlier `:` or `/` is
    // a skip row. A `GLOB '*:skip'` is broader and would resolve a row whose
    // own grammar happens to end in those five characters
    // (`mod:extra:skip`, `mod/path:skip`) — rows this migration was never
    // about, and which no producer of a skip row can mint.
    "UPDATE drift_events
         SET resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
       WHERE resource_type = 'module'
         AND resource_id LIKE '%:skip'
         AND instr(resource_id, ':') = length(resource_id) - 4
         AND instr(resource_id, '/') = 0
         AND resolved_by IS NULL AND resolved_at IS NULL;

     DELETE FROM managed_resources
       WHERE resource_type = 'module'
         AND resource_id LIKE '%:skip'
         AND instr(resource_id, ':') = length(resource_id) - 4
         AND instr(resource_id, '/') = 0;",
    // Migration 25: the per-scope scan stamp. `last_scan` dates a check of
    // the WHOLE machine, so a scoped (`--module`) check had nowhere to record
    // that it ran: it healed its rows and left the report undated, and every
    // verdict read off that report claimed a check nothing could point at.
    // Keyed by the owner token `Owner::token` spells (`module:nvim`), the
    // same grammar the Component Health row that reads it renders.
    "CREATE TABLE IF NOT EXISTS scoped_scans (
        scope TEXT PRIMARY KEY,
        timestamp TEXT NOT NULL
    );",
    // Migration 26: the cluster-owned backup cadences the device gateway
    // answered the last check-in with. Runtime state, not configuration: the
    // profile on disk is the machine's own declaration and is never rewritten
    // by a projection. It lives here rather than in the daemon's memory
    // because two processes need one answer — the daemon arms its timers from
    // it, and `cfgd backup list` renders the cadence those timers will
    // actually use. A check-in REPLACES the whole set, so a unit a policy
    // stopped scheduling falls back to the profile's own cadence rather than
    // running on a projection nothing renews.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS cluster_backup_schedules (
        name       TEXT PRIMARY KEY,
        schedule   TEXT NOT NULL,
        retention  INTEGER,
        checked_in_at TEXT NOT NULL
    );",
    // Migration 27: the drift rows a pre-fix tick recorded for a script, in
    // both shapes — a module's lifecycle hook (`module` / `<name>:script`) and
    // a profile's own inline lifecycle step (`script` / the raw body, plus the
    // `Running script` spelling an older cfgd keyed it under). Nothing checks a
    // script body, so a planned script is no longer divergence and
    // `action_drift_rows` mints no row for either; migration 24's reasoning
    // then applies unchanged to the rows already in the store. Minted by no
    // producer, healed by no apply, and re-found by no CLI check, such a row
    // would stand forever and hold every `--exit-code` surface at 5 with no
    // command able to clear it.
    //
    // The `managed_resources` tracking rows are deliberately left alone: they
    // record that this host RAN the scripts, which is a fact about the machine
    // rather than a finding about it, and the next apply re-records them.
    //
    // The module clause is migration 24's predicate over a seven-character
    // tail: the facet reader judges the FIRST separator, so only
    // `<name>:script` with no earlier `:` or `/` is a hook row.
    "UPDATE drift_events
         SET resolved_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
       WHERE resolved_by IS NULL AND resolved_at IS NULL
         AND (resource_type IN ('script', 'Running script')
              OR (resource_type = 'module'
                  AND resource_id LIKE '%:script'
                  AND instr(resource_id, ':') = length(resource_id) - 6
                  AND instr(resource_id, '/') = 0));",
    // Migration 28: the answer a reader gave the load-time migration prompt.
    // Keyed on the config file, because a host may hold several (`--config`, a
    // source checkout's own), and each is a separate document with its own
    // answer. `offered_keys` is the question itself: an answer covers a later
    // run only when every key that run found was already on the table when the
    // reader said yes or no, so a release that adds a field asks about it and
    // inherits no verdict on a different question.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS config_migrations (
        config_path  TEXT NOT NULL,
        api_version  TEXT NOT NULL,
        accepted     INTEGER NOT NULL,
        offered_keys TEXT NOT NULL,
        answered_at  TEXT NOT NULL,
        PRIMARY KEY (config_path, api_version)
    );",
    // Migration 29: what a tracking row IS and which manager installed it.
    // `resource_type` names the engine that wrote the row (`module`, `env`), so
    // every reader re-derived the resource from the id's shape and one that did
    // not (`-o json status`) reported a module's npm package as a `module`.
    // Both columns are written at apply time from here on; the backfill below
    // is `reconciler::recorded_resource_kind` in SQL, held equal to it by a pin
    // over real rows. A module package row's manager stays NULL: its id never
    // carried one. A `package` row's id is `<manager>/<package>`, so its
    // manager is the part before the first `/`, as
    // `state::split_package_resource_id` reads it.
    "ALTER TABLE managed_resources ADD COLUMN kind TEXT;
     ALTER TABLE managed_resources ADD COLUMN manager TEXT;
     UPDATE managed_resources SET
       kind = CASE
         WHEN resource_type = 'module'
              AND instr(resource_id, ':') > 0
              AND (instr(resource_id, '/') = 0
                   OR instr(resource_id, ':') < instr(resource_id, '/'))
         THEN CASE
           WHEN substr(resource_id, instr(resource_id, ':') + 1) = 'packages'
                OR substr(resource_id, instr(resource_id, ':') + 1) GLOB 'packages:*'
             THEN 'package'
           WHEN substr(resource_id, instr(resource_id, ':') + 1) = 'files'
                OR substr(resource_id, instr(resource_id, ':') + 1) GLOB 'files:*'
             THEN 'file'
           WHEN substr(resource_id, instr(resource_id, ':') + 1) = 'script'
                OR substr(resource_id, instr(resource_id, ':') + 1) GLOB 'script:*'
             THEN 'script'
           ELSE resource_type
         END
         WHEN resource_type = 'env' AND resource_id = 'refresh' THEN 'env-session'
         WHEN resource_type = 'env'
              AND (resource_id IN ('.cfgd.env', '.cfgd-env.ps1', 'cfgd-env.fish', 'cfgd.conf',
                                   'com.cfgd.user-environment.plist')
                   OR resource_id GLOB '*/.cfgd.env'
                   OR resource_id GLOB '*/.cfgd-env.ps1'
                   OR resource_id GLOB '*/cfgd-env.fish'
                   OR resource_id GLOB '*/cfgd.conf'
                   OR resource_id GLOB '*/com.cfgd.user-environment.plist')
           THEN 'env'
         WHEN resource_type = 'env' THEN 'env-rc'
         ELSE resource_type
       END,
       manager = CASE
         WHEN resource_type = 'package'
              AND instr(resource_id, '/') > 1
              AND length(resource_id) > instr(resource_id, '/')
         THEN substr(resource_id, 1, instr(resource_id, '/') - 1)
       END;",
    // Migration 30: the store's own identity, which a saved plan records so a
    // replay under another `--state-dir` is refused. Minted once, here, with
    // no input from the path: a store copied or moved to another directory
    // is the same store and keeps it, and a fresh store gets its own. An
    // upgraded store gains one at this migration, before any plan asks. The
    // value is a random UUIDv4 in its canonical spelling; the guard keeps a
    // replayed migration from minting a second row.
    "CREATE TABLE IF NOT EXISTS store_identity (id TEXT NOT NULL);
     INSERT INTO store_identity (id)
     SELECT lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4'
            || substr(lower(hex(randomblob(2))), 2) || '-'
            || substr('89ab', 1 + (random() & 3), 1)
            || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6)))
      WHERE NOT EXISTS (SELECT 1 FROM store_identity);",
    // Migration 31: which `spec.hostProfiles` entry this machine is bound to,
    // per config file. `name` NULL is a binding the reader removed on purpose,
    // which a hostname match must not replace. `fingerprint` is the hashed OS
    // machine ID the binding was made on, so a store copied to another
    // machine is told apart from the one it was made on.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS host_binding (
        config_path TEXT PRIMARY KEY,
        name        TEXT,
        fingerprint TEXT,
        bound_at    TEXT NOT NULL
    );",
    // Migration 32: the `allowedTargetPaths` (a JSON list) of the source that
    // delivered the file at a path, so a rollback, which reads no config, holds
    // the file it puts back to the same list.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS delivery_limits (
        file_path            TEXT PRIMARY KEY,
        source               TEXT NOT NULL,
        allowed_target_paths TEXT NOT NULL
    );",
    // Migration 33: what pruning `file_backups` still has to know of a path.
    // `displaced` is the user's content cfgd wrote over; `last` is the newest
    // pruned record, without its content, which the oldest record left is
    // compared with. `settled` marks a `last` that describes what the apply
    // deployed. `id` is the pruned row's own.
    // space-run-ok: a table definition's own column layout.
    "CREATE TABLE IF NOT EXISTS pruned_backups (
        file_path       TEXT NOT NULL,
        role            TEXT NOT NULL CHECK (role IN ('displaced', 'last')),
        settled         INTEGER NOT NULL,
        id              INTEGER NOT NULL,
        apply_id        INTEGER NOT NULL,
        content_hash    TEXT NOT NULL,
        content         BLOB NOT NULL,
        permissions     INTEGER,
        was_symlink     INTEGER NOT NULL,
        symlink_target  TEXT,
        oversized       INTEGER NOT NULL,
        backed_up_at    TEXT NOT NULL,
        existed         INTEGER NOT NULL,
        PRIMARY KEY (file_path, role)
    );",
    // Migration 34: whose content a record holds where its place among the
    // others does not tell. In `file_backups`, `user` marks what a rollback put
    // back of the user's own. In `pruned_backups`, `cfgd` marks a `displaced`
    // record found to hold content cfgd deployed.
    "ALTER TABLE file_backups ADD COLUMN owner TEXT;
     ALTER TABLE pruned_backups ADD COLUMN owner TEXT;",
    // Migration 35: from here on a path with no `delivery_limits` row is one of
    // unknown origin. The env files and shell rc lines an earlier version wrote
    // are the machine's own.
    "INSERT OR IGNORE INTO delivery_limits (file_path, source, allowed_target_paths)
         SELECT DISTINCT resource_id, '', '[]' FROM apply_journal
         WHERE action_type = 'env' AND status = 'completed';",
    // Migration 36: a record of a link and the content behind it, made before
    // links cfgd deploys were recorded without their source's content. An env
    // file or a patched file is written through a link of the user's, so its
    // content is what stood there.
    "UPDATE file_backups SET owner = 'older'
      WHERE owner IS NULL AND was_symlink = 1 AND oversized = 0 AND content_hash != ''
        AND file_path NOT IN (SELECT resource_id FROM apply_journal
                               WHERE action_type = 'env' AND resource_id IS NOT NULL)
        AND file_path NOT IN (SELECT file_path FROM module_file_manifest
                               WHERE strategy = 'Patch');",
    // Migration 37: the same exemption for a file the profile patched, which no
    // table names. That version recorded a link alone ahead of a write, and it
    // never planned a profile's link that was already in place, so the same link
    // recorded again with content by one apply was written through. A module's
    // link it did deploy again, and that one stays marked. The second statement
    // records that no source limits a file of the local config.
    "UPDATE file_backups SET owner = NULL
      WHERE owner = 'older'
        AND file_path NOT IN (SELECT file_path FROM module_file_manifest)
        AND EXISTS (
            SELECT 1 FROM apply_journal AS j
             WHERE j.apply_id = file_backups.apply_id AND j.action_type = 'file'
               AND j.resource_id = file_backups.file_path)
        AND EXISTS (
            SELECT 1 FROM file_backups AS ahead
             WHERE ahead.apply_id = file_backups.apply_id
               AND ahead.file_path = file_backups.file_path
               AND ahead.id < file_backups.id
               AND ahead.was_symlink = 1 AND ahead.oversized = 0
               AND ahead.content_hash = ''
               AND ahead.symlink_target = file_backups.symlink_target);
     WITH module_files AS (
         SELECT m.file_path, r.source FROM module_file_manifest AS m
           JOIN managed_resources AS r
             ON r.resource_type = 'module'
            AND substr(r.resource_id, 1, length(m.module_name) + 1) = m.module_name || ':'),
     declared AS (
         SELECT resource_id AS file_path, source FROM managed_resources
          WHERE resource_type = 'file'
         UNION SELECT file_path, source FROM module_files)
     INSERT OR IGNORE INTO delivery_limits (file_path, source, allowed_target_paths)
         SELECT DISTINCT file_path, '', '[]' FROM file_backups
          WHERE was_symlink = 1 AND oversized = 0 AND content_hash != ''
            AND file_path IN (SELECT file_path FROM declared WHERE source = 'local')
            AND file_path NOT IN (SELECT file_path FROM declared WHERE source != 'local');",
    // Migration 38: the same exemption for a file the profile patched before a
    // module took it over, which the module's manifest kept marked. A path the
    // profile and a module both deployed in one apply also has another record
    // there, of no file or of a link leading elsewhere, and stays marked.
    "UPDATE file_backups SET owner = NULL
      WHERE owner = 'older'
        AND file_path IN (SELECT file_path FROM module_file_manifest)
        AND EXISTS (
            SELECT 1 FROM apply_journal AS j
             WHERE j.apply_id = file_backups.apply_id AND j.action_type = 'file'
               AND j.resource_id = file_backups.file_path)
        AND EXISTS (
            SELECT 1 FROM file_backups AS ahead
             WHERE ahead.apply_id = file_backups.apply_id
               AND ahead.file_path = file_backups.file_path
               AND ahead.id < file_backups.id
               AND ahead.was_symlink = 1 AND ahead.oversized = 0
               AND ahead.content_hash = ''
               AND ahead.symlink_target = file_backups.symlink_target)
        AND NOT EXISTS (
            SELECT 1 FROM file_backups AS other
             WHERE other.apply_id = file_backups.apply_id
               AND other.file_path = file_backups.file_path
               AND other.symlink_target IS NOT file_backups.symlink_target);",
    // Migration 39: on a machine that never had a source, nothing limits any file
    // cfgd wrote, one the config has dropped since included. A subscription
    // removed since leaves its sequence number, and one that was only ever
    // composed leaves its name in the other tables.
    "INSERT OR IGNORE INTO delivery_limits (file_path, source, allowed_target_paths)
         SELECT file_path, '', '[]' FROM (
             SELECT file_path FROM file_backups
             UNION SELECT file_path FROM pruned_backups
             UNION SELECT file_path FROM module_file_manifest
             UNION SELECT resource_id FROM managed_resources WHERE resource_type = 'file')
          WHERE NOT EXISTS (SELECT 1 FROM config_sources)
            AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'config_sources')
            AND NOT EXISTS (SELECT 1 FROM source_config_hashes)
            AND NOT EXISTS (SELECT 1 FROM source_conflicts)
            AND NOT EXISTS (SELECT 1 FROM pending_decisions)
            AND NOT EXISTS (SELECT 1 FROM managed_resources WHERE source != 'local')
            AND NOT EXISTS (SELECT 1 FROM delivery_limits WHERE source != '');",
    // Migration 40: the applied modules a profile listed, itself or through
    // another module's `depends:`. Only for these does absence from the config
    // mean taken out of it: `--module` applies one that no profile lists.
    "CREATE TABLE IF NOT EXISTS listed_modules (module_name TEXT PRIMARY KEY);
     INSERT OR IGNORE INTO listed_modules (module_name)
         SELECT module_name FROM module_state
          WHERE last_applied IN (SELECT id FROM applies
                                  WHERE profile != '' AND profile NOT LIKE 'module:%');",
    // Migration 41: a module taken off this machine whose `modules.lock` entry
    // something else still needs. Its files are back, so it is no longer one a
    // profile listed: `--module` may put it here again.
    "CREATE TABLE IF NOT EXISTS modules_awaiting_unlock (module_name TEXT PRIMARY KEY);",
    // Migration 42: the module that declares a recorded resource. NULL is the
    // profile's. A row recorded before the column has NULL whoever declares it,
    // since nothing stored says which: the next apply writes it from the config.
    "ALTER TABLE managed_resources ADD COLUMN module TEXT;",
    // Migration 43: what cfgd last wrote at each path. A file an earlier version
    // wrote has no row, which reads as unknown until it is written again.
    "CREATE TABLE IF NOT EXISTS written_files (
         file_path TEXT PRIMARY KEY,
         content_hash TEXT,
         holds_secret INTEGER
     );",
    // Migration 44: whether that write came from a restore or a command, which
    // no config declares. A deploy is the only write recorded before.
    "ALTER TABLE written_files ADD COLUMN undeclared INTEGER NOT NULL DEFAULT 0;",
    // Migration 45: the hashes, one a line, of which a snapshot has to hold one
    // before the write counts as copied. NULL is a deploy of the whole file,
    // which the config can repeat. An earlier write of another kind may be the
    // content's only copy.
    "ALTER TABLE written_files ADD COLUMN needs_one_of TEXT;
     UPDATE written_files SET needs_one_of = COALESCE(content_hash, '') WHERE undeclared = 1;",
    // Migration 46: system settings recorded with the credentials of a URL in
    // their name or value. The ids are matched against ones composed without
    // them, so a row left as it was would match no setting. Two settings can
    // then share an id: the one applied last keeps it, the others are numbered.
    "UPDATE managed_resources
         SET resource_id = cfgd_system_id(resource_id) || ' (' || twin.nth || ')'
        FROM (SELECT id, ROW_NUMBER() OVER (
                         PARTITION BY cfgd_system_id(resource_id)
                             ORDER BY COALESCE(last_applied, 0) DESC, resource_id) AS nth
                FROM managed_resources
               WHERE resource_type = 'system' AND instr(resource_id, '//') > 0) AS twin
       WHERE managed_resources.id = twin.id AND twin.nth > 1;
     UPDATE managed_resources
         SET resource_id = cfgd_system_id(resource_id)
       WHERE resource_type = 'system' AND instr(resource_id, '//') > 0;
     UPDATE drift_events
         SET resource_id = cfgd_system_id(resource_id),
             expected = cfgd_display_url(expected),
             actual = cfgd_display_url(actual)
       WHERE resource_type = 'system'
         AND instr(resource_id || COALESCE(expected, '') || COALESCE(actual, ''), '//') > 0;
     UPDATE apply_journal
         SET resource_id = cfgd_system_id(resource_id)
       WHERE action_type = 'system' AND instr(resource_id, '//') > 0;
     UPDATE compliance_snapshots
         SET snapshot_json = cfgd_strip_json_urls(snapshot_json)
       WHERE instr(snapshot_json, '//') > 0 AND instr(snapshot_json, '@') > 0;
     UPDATE compliance_snapshots
         SET content_hash = cfgd_compliance_content_hash(snapshot_json, content_hash)
       WHERE instr(snapshot_json, '//') > 0;",
];

/// The row key a config file is recorded under, shared by every table keyed
/// on one (`config_migrations`, `host_binding`). The path is resolved through
/// any symlink when it exists, so a symlinked `cfgd.yaml` and its target, and
/// a CLI and a daemon handed either spelling, are one row. A file not written
/// yet keys on its deepest existing directory resolved and the rest appended
/// ([`crate::resolve_existing_ancestor`]), which is the key the file gets
/// once it exists. A key; nothing renders it.
fn config_row_key(config_path: &Path) -> String {
    let resolved = match std::fs::canonicalize(config_path) {
        Ok(real) => real,
        Err(_) => crate::resolve_existing_ancestor(&crate::absolutize_path(config_path)),
    };
    crate::to_posix_string(Path::new(
        crate::strip_windows_verbatim(&resolved.to_string_lossy()).as_ref(),
    ))
}

/// The key with `.` and `..` folded and no symlink resolved: the spelling
/// `config_migrations` rows were recorded under before the key resolved
/// symlinks.
fn lexical_config_row_key(config_path: &Path) -> String {
    crate::to_posix_string(crate::lexically_normalized(&crate::absolutize_path(
        config_path,
    )))
}

/// Make `cfgd_compliance_content_hash(snapshot_json, current_hash)` callable
/// from migration SQL.
///
/// A migration that rewrites a stored snapshot has to re-derive the digest
/// stored beside it, and that digest is not a hash of the stored bytes: it
/// ignores the collection timestamp those bytes carry, so that an unchanged
/// machine hashes equal across collections. SQLite can express neither the
/// SHA-256 nor the normalization, so the write path's own derivation is
/// registered as a scalar function and the migration stays a plain SQL
/// statement — the alternative is a typed side-channel in the runner, which
/// would make migration order depend on Rust code rather than on the array.
///
/// `current_hash` is the passthrough for a `snapshot_json` that will not parse:
/// a corrupt row keeps the digest it had rather than failing the function,
/// which inside the runner's EXCLUSIVE transaction would roll back the whole
/// migration and leave the store unopenable for good.
///
/// Deterministic and innocuous: same input, same output, no side effects, so
/// SQLite may cache and reorder calls freely.
fn register_sql_functions(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "cfgd_compliance_content_hash",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let snapshot_json = ctx.get_raw(0).as_str()?;
            let current_hash = ctx.get_raw(1).as_str()?;
            Ok(crate::compliance::snapshot_json_content_hash(snapshot_json)
                .unwrap_or_else(|_| current_hash.to_owned()))
        },
    )?;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("cfgd_display_url", 1, flags, |ctx| {
        let text = ctx.get_raw(0).as_str_or_null()?;
        Ok(text.map(crate::display_url_value))
    })?;
    // Splits where `system_resource_key` joins, so a key reads as it did there.
    conn.create_scalar_function("cfgd_system_id", 1, flags, |ctx| {
        let id = ctx.get_raw(0).as_str()?;
        Ok(match id.split_once('.') {
            Some((configurator, key)) => crate::reconciler::system_resource_key(configurator, key),
            None => id.to_owned(),
        })
    })?;
    conn.create_scalar_function("cfgd_strip_json_urls", 1, flags, |ctx| {
        let json = ctx.get_raw(0).as_str()?;
        let Ok(mut value) = serde_json::from_str(json) else {
            return Ok(json.to_owned());
        };
        crate::strip_json_urls(&mut value);
        Ok(value.to_string())
    })?;
    Ok(())
}

/// SQLite-backed state store for cfgd.
pub struct StateStore {
    pub(in crate::state) conn: Connection,
    /// Set for the duration of an [`StateStore::in_transaction`] call, so a
    /// nested call is caught at the call site that broke the rule instead of
    /// surfacing as a generic `BEGIN`-inside-`BEGIN` database error.
    in_transaction: Cell<bool>,
    /// Whether every other user was found to be kept out when it was opened.
    owner_only: bool,
}

/// Rolls back an open [`StateStore::in_transaction`] batch unless it committed.
///
/// The `?` in `in_transaction` is what makes this a guard rather than a match
/// arm: an early return from `f` must not leave the connection inside a
/// transaction, because every later write on this store would then join a batch
/// nobody will commit.
struct TransactionGuard<'a> {
    conn: &'a Connection,
    finished: bool,
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

/// Clears [`StateStore::in_transaction`]'s nesting flag on drop, so an early
/// `?` return or a panic inside `f` still leaves the next, sequential call
/// free to proceed rather than finding the flag stuck `true` forever.
struct NestingGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for NestingGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

impl StateStore {
    /// Open or create a state store at the default location.
    /// Uses `~/.local/state/cfgd/state.db`.
    pub fn open_default() -> Result<Self> {
        Self::open_in_dir(&default_state_dir()?)
    }

    /// The database file this store is connected to, or `None` when it is not
    /// backed by one.
    ///
    /// sqlite answers an EMPTY path for a temporary or in-memory database, which
    /// is normalized to `None` here so the two "no file" answers are one and a
    /// caller never asks the filesystem about `""`.
    ///
    /// For a holder that keeps a connection open across units of work: cfgd
    /// itself relocates the database (the legacy-state-dir migration inside
    /// [`Self::open`]), and a connection survives that relocation attached to an
    /// inode the path no longer names. Comparing this path's
    /// [`crate::file_identity`] against the one captured at open is how such a
    /// holder notices, since neither sqlite nor the filesystem reports it.
    pub fn db_path(&self) -> Option<&Path> {
        self.conn
            .path()
            .filter(|path| !path.is_empty())
            .map(Path::new)
    }

    /// Open or create the state store at `scope`'s default location — the
    /// fallback for a daemon path whose materialized state dir is absent:
    /// re-deriving from scope either lands on the same directory the loop
    /// would have carried or fails the same way the materialization did,
    /// where an unqualified [`Self::open_default`] would silently hand a
    /// system-scope daemon the per-user store.
    pub fn open_default_for(scope: crate::Scope) -> Result<Self> {
        Self::open_in_dir(&default_state_dir_for(scope)?)
    }

    /// Open or create the canonical [`STATE_DB_FILENAME`] DB inside `dir`,
    /// creating the directory if needed. Every state-dir override resolves the
    /// DB through here so it cannot drift from the default-location filename.
    ///
    /// # Errors
    ///
    /// Those of [`check_dir_writable`] and [`Self::open`].
    pub fn open_in_dir(dir: &Path) -> Result<Self> {
        create_state_dir(dir).map_err(|_| StateError::DirectoryNotWritable {
            path: dir.to_path_buf(),
        })?;
        // Creating it is a no-op when the dir already exists, so an existing
        // read-only state dir would otherwise reach Connection::open and fail with
        // a generic "state database error" that names no path.
        check_dir_writable(dir)?;
        Self::open(&dir.join(STATE_DB_FILENAME))
    }

    /// Open the existing store at `path` for reading, creating and migrating
    /// nothing.
    ///
    /// For a caller that diagnoses the store without changing it (`cfgd
    /// doctor`): a store that is not there stays absent, one behind the
    /// current schema is read as it is, and no file appears beside it. Every
    /// write through the returned handle fails.
    ///
    /// A WAL-mode store with no `-wal` file had no open writer when it was
    /// looked at, so it is opened `immutable`, which reads the database file
    /// alone and creates neither the `-shm` nor the `-wal` file SQLite's
    /// locking would otherwise make.
    /// A store with a `-wal` file is opened read-only through the ordinary
    /// locking, because the log may hold committed rows the database file
    /// does not. When its `-shm` file is missing, the open is refused before
    /// SQLite sees the path, and the store is left exactly as it was found:
    /// SQLite cannot read the log without that file and, on Windows, creates
    /// it even for a read-only connection.
    ///
    /// # Errors
    ///
    /// [`StateError::StoreOfAnotherUser`] when the store is another user's and
    /// this process cannot read it, [`StateError::DirectoryOfAnotherUser`] when
    /// its directory is and cannot be entered, and a database error when `path` names no
    /// file, a file that is not a SQLite database, or a `-wal` store whose
    /// `-shm` file is missing.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        Self::open_as_found(path).map_err(|e| owner_only::name_the_owner(path, e))
    }

    fn open_as_found(path: &Path) -> Result<Self> {
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let sidecar = |suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            Path::new(&name).exists()
        };
        let uri_flags = flags | rusqlite::OpenFlags::SQLITE_OPEN_URI;
        let conn = if !sidecar("-wal") {
            Connection::open_with_flags(sqlite_uri(path, "immutable=1"), uri_flags)?
        } else if sidecar("-shm") {
            Connection::open_with_flags(path, flags)?
        } else {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some(format!(
                    "{}-shm is missing beside its -wal file",
                    path.display()
                )),
            )
            .into());
        };
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // A path naming a file that is not a database opens anyway; the first
        // read is what refuses it.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        register_sql_functions(&conn)?;
        Ok(Self {
            conn,
            in_transaction: Cell::new(false),
            owner_only: false,
        })
    }

    /// Open or create a state store at the given path, and take every other
    /// user's access to its files away. A store that keeps some, because it
    /// belongs to another user for one, opens all the same and is named by
    /// [`take_exposed_stores`].
    ///
    /// # Errors
    ///
    /// [`StateError::StoreOfAnotherUser`] when the store is another user's and
    /// this process cannot read it, [`StateError::DirectoryOfAnotherUser`] when
    /// its directory is and cannot be entered, [`StateError::FilesystemIo`] when
    /// a new one cannot be created, and a database error otherwise.
    pub fn open(path: &Path) -> Result<Self> {
        let owner_only = owner_only::restrict(path)?;
        Self::open_restricted(path, owner_only).map_err(|e| owner_only::name_the_owner(path, e))
    }

    fn open_restricted(path: &Path, owner_only: bool) -> Result<Self> {
        let conn = Connection::open(path)?;
        // `synchronous=NORMAL` is the WAL-mode counterpart of the default
        // `FULL`: a committing writer stops fsyncing the WAL on every commit and
        // syncs at checkpoints instead. It is safe precisely BECAUSE `WAL` is
        // set on the line above it — under WAL, `NORMAL` still cannot lose or
        // corrupt a committed transaction when the PROCESS dies (the WAL is
        // durable in the page cache and replayed on the next open); the window
        // it trades away is an OS crash or power loss between commit and
        // checkpoint, which costs the most recent applies' journal rows on a
        // machine that just lost power mid-apply. An apply writes one row per
        // action plus a backup blob per touched file, and paying a disk sync for
        // each was the single largest fixed cost of a large apply.
        enable_wal(&conn, BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        register_sql_functions(&conn)?;
        // The first read is what makes SQLite create the log files, and nothing
        // is written to them until they are restricted.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
        let owner_only = owner_only::restrict_files(path) && owner_only;

        let mut store = Self {
            conn,
            in_transaction: Cell::new(false),
            owner_only,
        };
        store.run_migrations()?;
        Ok(store)
    }

    /// Run `f` with every write it performs committed as ONE transaction.
    ///
    /// Every `StateStore` write method takes `&self` and so runs in SQLite's
    /// implicit per-statement transaction: a run recording a hundred managed
    /// resources took a hundred commits, each one a WAL write and (before
    /// `synchronous=NORMAL`) a disk sync. Wrap a LOOP of writes in this and the
    /// whole loop costs one.
    ///
    /// `f` returning `Err` rolls the batch back, so a partially-recorded loop
    /// never survives the failure that interrupted it — the caller's `?`
    /// already abandons the run at that point, and half a bookkeeping sweep is
    /// worse to reason about than none. A panic inside `f` rolls back too, via
    /// the guard's `Drop`.
    ///
    /// NOT for a write whose whole value is being on disk BEFORE the next thing
    /// happens: the journal's per-action begin/finish rows and the pre-action
    /// file backups are the record a crashed apply is reconstructed from, and
    /// batching them would lose exactly the rows describing the action that
    /// crashed. Transactions do not nest — never call this from inside `f`.
    /// A debug build catches the violation here, at the call site that broke
    /// the rule, with a `debug_assert` naming it; release behavior is
    /// unchanged and still fails with the generic `BEGIN`-inside-`BEGIN`
    /// database error the inner `BEGIN` reports.
    ///
    /// The error type is `f`'s own, so a batch whose last step is a write
    /// outside the database (`cfgd source replace` rewriting `cfgd.yaml`)
    /// rolls the rows back on that write's failure and reports it whole.
    pub fn in_transaction<T, E: From<crate::errors::CfgdError>>(
        &self,
        f: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        debug_assert!(
            !self.in_transaction.get(),
            "StateStore::in_transaction does not nest — never call this from inside `f`"
        );
        self.in_transaction.set(true);
        let _nesting_guard = NestingGuard {
            flag: &self.in_transaction,
        };

        let batch = |sql| {
            self.conn
                .execute_batch(sql)
                .map_err(crate::errors::CfgdError::from)
        };
        batch("BEGIN")?;
        let mut guard = TransactionGuard {
            conn: &self.conn,
            finished: false,
        };
        let value = f()?;
        batch("COMMIT")?;
        guard.finished = true;
        Ok(value)
    }

    /// Run `f` as one batch: in a transaction of its own, or as part of the one
    /// that is open already.
    pub(super) fn in_one_transaction(&self, f: impl FnOnce() -> Result<()>) -> Result<()> {
        match self.in_transaction.get() {
            true => f(),
            false => self.in_transaction(f),
        }
    }

    /// Create an empty store in memory, which writes no file: for a preview on
    /// a machine with no `state.db`, and for tests. Its identity is
    /// [`MEMORY_STORE_ID`].
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        register_sql_functions(&conn)?;

        let mut store = Self {
            conn,
            in_transaction: Cell::new(false),
            owner_only: true,
        };
        store.run_migrations()?;
        store
            .conn
            .execute("UPDATE store_identity SET id = ?1", [MEMORY_STORE_ID])?;
        Ok(store)
    }

    /// Remove the `backup_runs` table so the next read or write of it fails.
    ///
    /// The seam for a caller's state-store-failure arm, which in production is
    /// reached only by a refused query (a full disk, a locked or corrupt DB)
    /// and is otherwise untestable: the connection is private to this module,
    /// so a consumer's test cannot break the schema by hand. The migrations are
    /// gated on the schema version, so a reopen does not put the table back —
    /// which is what lets a `cfgd`-crate test reach the degraded path of a
    /// command that opens the store itself.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn drop_backup_runs_table(&self) -> Result<()> {
        self.conn.execute("DROP TABLE backup_runs", [])?;
        Ok(())
    }

    fn run_migrations(&mut self) -> Result<()> {
        // Use EXCLUSIVE transaction to serialize concurrent migration attempts
        // (e.g. parallel cargo test processes sharing the same state DB).
        self.conn
            .execute_batch("BEGIN EXCLUSIVE")
            .map_err(|e| StateError::MigrationFailed {
                message: format!("failed to acquire migration lock: {e}"),
            })?;

        let current_version = self.schema_version().inspect_err(|_| {
            if let Err(rb) = self.conn.execute_batch("ROLLBACK") {
                tracing::error!("rollback after schema_version read failure also failed: {rb}");
            }
        })?;

        for (i, migration) in MIGRATIONS.iter().enumerate() {
            if i >= current_version {
                self.conn.execute_batch(migration).map_err(|e| {
                    if let Err(rb) = self.conn.execute_batch("ROLLBACK") {
                        tracing::error!("rollback after migration {i} failure also failed: {rb}");
                    }
                    StateError::MigrationFailed {
                        message: format!("migration {}: {}", i, e),
                    }
                })?;
                // Set version automatically — no hardcoded UPDATE in migration SQL
                let new_version = (i + 1) as i64;
                self.conn
                    .execute(
                        "UPDATE schema_version SET version = ?1",
                        rusqlite::params![new_version],
                    )
                    .map_err(|e| {
                        if let Err(rb) = self.conn.execute_batch("ROLLBACK") {
                            tracing::error!(
                                "rollback after schema_version update failure also failed: {rb}"
                            );
                        }
                        StateError::MigrationFailed {
                            message: format!("migration {}: failed to update version: {}", i, e),
                        }
                    })?;
            }
        }

        self.conn
            .execute_batch("COMMIT")
            .map_err(|e| StateError::MigrationFailed {
                message: format!("failed to commit migrations: {e}"),
            })?;

        Ok(())
    }

    /// The identity minted for this store when it was created: a UUIDv4
    /// string that follows the database file wherever it is copied or moved,
    /// and that no other store shares. A store held in memory answers
    /// [`MEMORY_STORE_ID`].
    ///
    /// Read here, and minted by the migration alone: a store with no identity
    /// row is [`StateError::IdentityMissing`], because a fresh id on read would
    /// give two reads of one store two answers.
    pub fn store_id(&self) -> Result<String> {
        self.conn
            .query_row("SELECT id FROM store_identity LIMIT 1", [], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| StateError::IdentityMissing.into())
    }

    /// Whether every migration this build carries has run on this store.
    ///
    /// A store an older cfgd wrote and nothing has opened for writing since
    /// is behind, and lacks the tables the later migrations create: a reader
    /// holding it through [`Self::open_read_only`] asks here before it reads
    /// one of them.
    pub fn schema_is_current(&self) -> Result<bool> {
        Ok(self.schema_version()? >= MIGRATIONS.len())
    }

    /// The applied-migration count, or `0` for a database that has never run
    /// one. A read failure (locked, corrupt, mid-crash file) must propagate
    /// rather than fold to `0`: several migrations are `ALTER TABLE ... ADD
    /// COLUMN`, which is not idempotent, so a spurious `0` here makes
    /// [`Self::run_migrations`] replay them against a database that already
    /// has the column and abort with "duplicate column name" — turning a
    /// transient read error into a permanent open failure. The only
    /// legitimate `0` is "the `schema_version` table itself does not exist
    /// yet", checked directly rather than inferred from whatever error a
    /// missing table happens to raise.
    fn schema_version(&self) -> Result<usize> {
        let table_exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'",
            [],
            |row| row.get(0),
        )?;
        if table_exists == 0 {
            return Ok(0);
        }

        let version: i64 =
            self.conn
                .query_row("SELECT version FROM schema_version", [], |row| row.get(0))?;
        Ok(version as usize)
    }
}

/// Compute SHA256 hash of a serializable plan for deduplication.
pub fn plan_hash(data: &str) -> String {
    crate::sha256_hex(data.as_bytes())
}

/// Default per-user state directory (SQLite state DB, backups).
///
/// Resolution order:
/// 1. `CFGD_STATE_DIR` when set (a leading `~` expanded) — back-compat short-circuit, wins
///    over everything.
/// 2. the platform-native state location with a `cfgd` segment, honoring
///    `XDG_STATE_HOME`:
///    - Linux: `$XDG_STATE_HOME/cfgd` (default `~/.local/state/cfgd`)
///    - macOS/Windows: `BaseDirs::state_dir()` is `None`, so fall back to the
///      data-local dir nested under a `state/` segment
///      (macOS `~/Library/Application Support/cfgd/state`,
///      Windows `%LOCALAPPDATA%\cfgd\state`).
///
/// Resolves home through the same policy config discovery uses (HOME on Unix,
/// USERPROFILE/HOME on Windows). With no home, an absolute `$XDG_STATE_HOME`
/// places the directory at `$XDG_STATE_HOME/cfgd` on every platform, as an
/// absolute `$XDG_CONFIG_HOME` places the config; with neither, resolution
/// errors, so an unset HOME never creates an orphan state.db beside a config
/// error.
///
/// Honors the [`crate::TestHomeGuard`] thread-local override (test builds
/// resolve a Linux-shaped `~/.local/state/cfgd` under the override home) so
/// tests never write to the real state directory.
pub fn default_state_dir() -> Result<PathBuf> {
    default_state_dir_for(Scope::User)
}

/// Scope-aware state directory.
///
/// Precedence (highest first): `CFGD_STATE_DIR` (a leading `~` expanded), systemd's
/// `$STATE_DIRECTORY`, then the scope default. [`Scope::User`] is the frozen
/// resolution documented on [`default_state_dir`]. [`Scope::System`] is the
/// absolute machine-wide state root (Linux `/var/lib/cfgd`, macOS
/// `/Library/Application Support/cfgd/state`, Windows `%ProgramData%\cfgd\state`)
/// and consults no home directory, so it never errors. Pure path logic.
pub fn default_state_dir_for(scope: Scope) -> Result<PathBuf> {
    if let Some(dir) = crate::dir_env(crate::CFGD_STATE_DIR_ENV) {
        // home-refusal-ok: cfgd's own state directory, where a `~` with no home refuses the run
        // before it opens a store or plans
        return crate::expand_tilde(Path::new(&dir), "state directory");
    }
    if let Some(dir) = crate::systemd_dir("STATE_DIRECTORY") {
        return Ok(dir);
    }
    scope_state_dir(scope)
}

/// The state directory of `scope` when nothing names another one.
fn scope_state_dir(scope: Scope) -> Result<PathBuf> {
    if scope.is_system() {
        return Ok(system_state_dir());
    }
    if let Some(home) = crate::test_home_override() {
        return Ok(home.join(".local").join("state").join("cfgd"));
    }
    #[cfg(not(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_arch = "wasm32"
    )))]
    {
        user_state_dir_under(
            crate::xdg_home_cfgd("XDG_STATE_HOME"),
            crate::home_dir_var(),
        )
    }
    #[cfg(any(
        windows,
        target_os = "macos",
        target_os = "ios",
        target_arch = "wasm32"
    ))]
    {
        let Some(base) = crate::user_base_dirs() else {
            return crate::xdg_home_cfgd("XDG_STATE_HOME").ok_or(
                crate::errors::ConfigError::HomeDirectoryUnresolved { role: "state" }.into(),
            );
        };
        Ok(match base.state_dir() {
            Some(state) => state.join("cfgd"),
            None => base.data_local_dir().join("cfgd").join("state"),
        })
    }
}

/// The per-user state directory past every override: `xdg` (what
/// [`crate::xdg_home_cfgd`] read from `XDG_STATE_HOME`), else
/// `<home>/.local/state/cfgd`.
///
/// `directories` reads `XDG_STATE_HOME` straight off the process environment
/// on these platforms, so the resolution is spelled out here over
/// [`crate::dir_env_os`].
#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32"
)))]
pub(crate) fn user_state_dir_under(xdg: Option<PathBuf>, home: Option<String>) -> Result<PathBuf> {
    xdg.or_else(|| {
        home.map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("cfgd")
        })
    })
    .ok_or(crate::errors::ConfigError::HomeDirectoryUnresolved { role: "state" }.into())
}

/// The machine-wide state root: Linux `/var/lib/cfgd`, macOS
/// `/Library/Application Support/cfgd/state`, Windows `%ProgramData%\cfgd\state`.
/// Absolute on every platform — never consults a home directory.
pub(crate) fn system_state_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        PathBuf::from("/var/lib/cfgd")
    }
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/cfgd/state")
    }
    #[cfg(windows)]
    {
        crate::program_data_dir().join("cfgd").join("state")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        PathBuf::from("/var/lib/cfgd")
    }
}

/// Crash-safe move of the state DB (and any unfolded WAL/SHM sidecars) from a
/// legacy directory to a new one. Returns `true` when a DB was migrated,
/// `false` when there was nothing to do.
///
/// Never clobbers: when a DB already exists at `new_dir` the legacy DB is left
/// in place and `false` is returned, so a partial earlier migration (or a fresh
/// install that already wrote to the new location) is never overwritten.
///
/// Before moving, a best-effort `wal_checkpoint(TRUNCATE)` is run against a bare
/// connection (no schema migrations) to fold the WAL into the main DB file. When
/// the checkpoint succeeds the folded sidecars are removed; when it fails (a
/// locked or degraded DB) the sidecars — snapshotted before any connection opens,
/// since opening one would let SQLite delete them — are recreated beside the
/// moved DB so no committed-but-unfolded data is lost.
pub fn migrate_state_db(legacy_dir: &Path, new_dir: &Path) -> Result<bool> {
    let legacy_db = legacy_dir.join(STATE_DB_FILENAME);
    let new_db = new_dir.join(STATE_DB_FILENAME);
    if !store_exists(&legacy_db)? {
        return Ok(false);
    }
    // A DB already at the destination is authoritative — never overwrite it.
    if store_exists(&new_db)? {
        return Ok(false);
    }

    // The moved file keeps this mode. A failure is named when the store is next
    // opened at its new path.
    let _ = owner_only::restrict_file(&legacy_db, None);

    // Snapshot the sidecar bytes BEFORE opening any connection: opening (and
    // dropping) a connection to the DB makes SQLite delete what it judges to be
    // stale `-wal`/`-shm` files, which would destroy the recovery copies before
    // the checkpoint-failure branch below could carry them across. Read them up
    // front so a degraded/locked DB never loses committed-but-unfolded data.
    let sidecars: Vec<(&str, Vec<u8>)> = ["-wal", "-shm"]
        .into_iter()
        .filter_map(|suffix| {
            let path = legacy_dir.join(format!("{STATE_DB_FILENAME}{suffix}"));
            std::fs::read(&path).ok().map(|bytes| (suffix, bytes))
        })
        .collect();

    // Fold the WAL into the main DB so the moved file is self-contained. A bare
    // connection is used (not StateStore::open) so this never runs schema
    // migrations on an old DB mid-move. Failure (locked/degraded DB) is captured
    // and recovered from below by writing the snapshotted sidecars instead.
    let checkpointed = match Connection::open(&legacy_db) {
        Ok(conn) => conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .is_ok(),
        Err(_) => false,
    };

    create_state_dir(new_dir).map_err(|e| StateError::FilesystemIo {
        path: new_dir.to_path_buf(),
        source: e,
    })?;
    crate::move_file(&legacy_db, &new_db).map_err(|e| StateError::FilesystemIo {
        path: new_db.clone(),
        source: e,
    })?;

    // When the checkpoint succeeded the WAL is folded and truncated, so the moved
    // DB is self-contained and the sidecars hold nothing extra — drop any that
    // survive at legacy. When it failed, recreate the snapshotted sidecars beside
    // the moved DB so committed-but-unfolded data is preserved.
    if checkpointed {
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(legacy_dir.join(format!("{STATE_DB_FILENAME}{suffix}")));
        }
    } else {
        for (suffix, bytes) in &sidecars {
            let new_sidecar = new_dir.join(format!("{STATE_DB_FILENAME}{suffix}"));
            let _ = owner_only::private_file(&new_sidecar, bytes)
                // unrecorded-write-ok: cfgd's own state store, moved to its new directory
                .and_then(|file| file.persist(&new_sidecar).map_err(|e| e.error));
            let _ = std::fs::remove_file(legacy_dir.join(format!("{STATE_DB_FILENAME}{suffix}")));
        }
    }

    Ok(true)
}

#[cfg(test)]
mod tests;
