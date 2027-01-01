use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex as PlMutex;
use r2d2::{Pool, PooledConnection};
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};

use super::errors::GatewayError;
use crate::metrics::Metrics;

mod bootstrap;
mod cleanup;
mod credentials;
mod devices;
mod enrollment;
mod events;
mod types;
mod user_keys;

// _tx free fns are re-exported only when called from outside `gateway::db` (api, web).
// Sub-files reach each other directly via `super::<sub>::*`; internal-only _tx fns stay
// at their definition site.
pub(in crate::gateway) use bootstrap::validate_and_consume_bootstrap_token_tx;
pub(in crate::gateway) use credentials::create_device_credential_tx;
pub(in crate::gateway) use devices::{
    get_device_tx, get_fleet_status_tx, list_devices_paginated_tx, register_device_tx,
    shown_compliance, update_checkin_tx,
};
pub(in crate::gateway) use events::{
    list_checkin_events_tx, list_drift_events_tx, record_checkin_tx, record_drift_event_tx,
};
pub use types::{
    BootstrapToken, CheckinEvent, Device, DeviceCredential, DeviceStatus, DriftEvent,
    EnrollmentChallenge, FleetEvent, UserPublicKey,
};

pub(super) type ReaderPool = Pool<SqliteConnectionManager>;
pub(super) type ReaderConn = PooledConnection<SqliteConnectionManager>;

const DEFAULT_READER_POOL_SIZE: u32 = 16;
const POOL_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SQLITE_MMAP_SIZE: i64 = 268_435_456; // 256 MiB

const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS devices (
        id TEXT PRIMARY KEY,
        hostname TEXT NOT NULL,
        os TEXT NOT NULL,
        arch TEXT NOT NULL,
        last_checkin TEXT NOT NULL,
        config_hash TEXT NOT NULL,
        status TEXT NOT NULL,
        desired_config TEXT
    );
    CREATE TABLE IF NOT EXISTS drift_events (
        id TEXT PRIMARY KEY,
        device_id TEXT NOT NULL,
        timestamp TEXT NOT NULL,
        details TEXT NOT NULL,
        FOREIGN KEY (device_id) REFERENCES devices(id)
    );
    CREATE TABLE IF NOT EXISTS checkin_events (
        id TEXT PRIMARY KEY,
        device_id TEXT NOT NULL,
        timestamp TEXT NOT NULL,
        config_hash TEXT NOT NULL,
        config_changed INTEGER NOT NULL DEFAULT 0,
        FOREIGN KEY (device_id) REFERENCES devices(id)
    );
    CREATE TABLE IF NOT EXISTS bootstrap_tokens (
        id TEXT PRIMARY KEY,
        token_hash TEXT NOT NULL UNIQUE,
        username TEXT NOT NULL,
        team TEXT,
        created_at TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        used_at TEXT,
        used_by_device TEXT
    );
    CREATE TABLE IF NOT EXISTS device_credentials (
        device_id TEXT PRIMARY KEY,
        api_key_hash TEXT NOT NULL UNIQUE,
        username TEXT NOT NULL,
        team TEXT,
        created_at TEXT NOT NULL,
        last_used TEXT,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS user_public_keys (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        key_type TEXT NOT NULL,
        public_key TEXT NOT NULL,
        fingerprint TEXT NOT NULL,
        label TEXT,
        created_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS enrollment_challenges (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        device_id TEXT NOT NULL,
        hostname TEXT NOT NULL,
        os TEXT NOT NULL,
        arch TEXT NOT NULL,
        nonce TEXT NOT NULL,
        created_at TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        consumed INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_drift_events_device_id ON drift_events(device_id);
    CREATE INDEX IF NOT EXISTS idx_drift_events_timestamp ON drift_events(timestamp);
    CREATE INDEX IF NOT EXISTS idx_checkin_events_device_id ON checkin_events(device_id);
    CREATE INDEX IF NOT EXISTS idx_checkin_events_timestamp ON checkin_events(timestamp);
    CREATE INDEX IF NOT EXISTS idx_user_public_keys_username ON user_public_keys(username);
    CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
    INSERT INTO schema_version (version) VALUES (0);",
    // Migration 1: add desired_config column for databases created prior to this schema.
    "ALTER TABLE devices ADD COLUMN desired_config TEXT;",
    // Migration 2: add compliance_summary column to store last-reported compliance data.
    "ALTER TABLE devices ADD COLUMN compliance_summary TEXT;",
    // Migration 3: push observability — last_pushed_at (re-push timestamp).
    "ALTER TABLE devices ADD COLUMN last_pushed_at TEXT;",
    // Migration 4: push observability — generation counter (distinguishes an
    // identical re-push from "nothing happened").
    "ALTER TABLE devices ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;",
    // Migration 5: a report an older gateway stored whole loses the credentials
    // of the URLs in it, as a report stored today does.
    "UPDATE drift_events SET details = shown_details(details) WHERE details LIKE '%//%';
    UPDATE devices SET compliance_summary = shown_compliance(compliance_summary)
        WHERE compliance_summary LIKE '%//%';",
];

/// How many migrations come before the one that removes stored URL credentials.
const CREDENTIALS_MIGRATION: usize = 5;

/// The SQL functions the migrations call.
fn register_migration_functions(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("shown_details", 1, flags, |row| {
        Ok(events::shown_details(row.get(0)?))
    })?;
    conn.create_scalar_function("shown_compliance", 1, flags, |row| {
        let stored: String = row.get(0)?;
        Ok(serde_json::from_str(&stored)
            .map(shown_compliance)
            .and_then(|report| serde_json::to_string(&report))
            .unwrap_or_else(|_| cfgd_core::display_urls_in(&stored)))
    })
}

// --- Connection init / pool helpers ---

/// Applied to every reader connection.
fn init_reader(conn: &mut Connection) -> rusqlite::Result<()> {
    cfgd_core::state::enable_wal(conn, SQLITE_BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA synchronous=FULL;
         PRAGMA foreign_keys=ON;
         PRAGMA temp_store=MEMORY;
         PRAGMA query_only=ON;",
    )?;
    conn.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE)?;
    Ok(())
}

/// Applied to the dedicated writer connection.
fn init_writer(conn: &mut Connection) -> rusqlite::Result<()> {
    cfgd_core::state::enable_wal(conn, SQLITE_BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA synchronous=FULL;
         PRAGMA foreign_keys=ON;
         PRAGMA temp_store=MEMORY;
         PRAGMA secure_delete=ON;",
    )?;
    conn.pragma_update(None, "mmap_size", SQLITE_MMAP_SIZE)?;
    Ok(())
}

#[derive(Debug)]
struct ReaderCustomizer;

impl r2d2::CustomizeConnection<Connection, rusqlite::Error> for ReaderCustomizer {
    fn on_acquire(&self, conn: &mut Connection) -> Result<(), rusqlite::Error> {
        init_reader(conn)
    }
    fn on_release(&self, conn: Connection) {
        // Fire PRAGMA optimize on release; ignore errors (best-effort hint).
        let _ = conn.execute_batch("PRAGMA optimize;");
    }
}

fn reader_pool_size_from_env() -> u32 {
    std::env::var(cfgd_core::CFGD_GATEWAY_DB_READ_POOL_SIZE_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n: &u32| n >= 1)
        .unwrap_or(DEFAULT_READER_POOL_SIZE)
}

async fn spawn_blocking_db<F, R>(f: F) -> Result<R, GatewayError>
where
    F: FnOnce() -> Result<R, GatewayError> + Send + 'static,
    R: Send + 'static,
{
    // long-line-ok: a hatch is read off its own line, so it cannot wrap
    // spawn-blocking-ok: closure resolves no home paths (sqlite work on an already-open pool connection)
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "db task panicked or was cancelled");
            Err(GatewayError::DatabaseTaskPanicked)
        }
    }
}

fn map_pool_err(e: r2d2::Error) -> GatewayError {
    GatewayError::PoolExhausted(e.to_string())
}

fn acquire_reader(
    pool: &ReaderPool,
    metrics: &Option<Metrics>,
) -> Result<ReaderConn, GatewayError> {
    let t0 = Instant::now();
    let conn = pool.get().map_err(map_pool_err)?;
    if let Some(m) = metrics {
        m.db_pool_wait_seconds.observe(t0.elapsed().as_secs_f64());
    }
    Ok(conn)
}

fn acquire_writer<'a>(
    writer: &'a PlMutex<Connection>,
    metrics: &Option<Metrics>,
) -> parking_lot::MutexGuard<'a, Connection> {
    let t0 = Instant::now();
    let guard = writer.lock();
    if let Some(m) = metrics {
        m.db_writer_wait_seconds.observe(t0.elapsed().as_secs_f64());
    }
    guard
}

#[derive(Clone)]
pub struct ServerDb {
    pub(in crate::gateway::db) readers: Arc<ReaderPool>,
    pub(in crate::gateway::db) writer: Arc<PlMutex<Connection>>,
    pub(in crate::gateway::db) metrics: Option<Metrics>,
}

impl ServerDb {
    pub fn open(path: &str) -> Result<Self, GatewayError> {
        Self::open_with_config(path, reader_pool_size_from_env(), POOL_CONNECTION_TIMEOUT)
    }

    /// Open with explicit reader pool size and connection timeout.
    /// Exposed for tests that need to trigger pool exhaustion deterministically
    /// or exercise concurrency shapes that depend on pool sizing.
    ///
    /// Ordering: the writer connection is established and migrations run
    /// BEFORE the reader pool is built. This avoids a race where a short
    /// `connection_timeout` (e.g. 50 ms for pool-exhaustion tests) would cause
    /// the initial reader pool connection to time out while SQLite was still
    /// creating the database file.
    pub fn open_with_config(
        path: &str,
        reader_pool_size: u32,
        connection_timeout: std::time::Duration,
    ) -> Result<Self, GatewayError> {
        let mut writer = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(GatewayError::Database)?;
        init_writer(&mut writer).map_err(GatewayError::Database)?;
        run_migrations_on_conn(&mut writer)?;

        let manager = SqliteConnectionManager::file(path)
            .with_flags(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE);
        let min_idle = if reader_pool_size >= 2 { Some(2) } else { None };
        let readers = Pool::builder()
            .max_size(reader_pool_size)
            .min_idle(min_idle)
            .connection_timeout(connection_timeout)
            .connection_customizer(Box::new(ReaderCustomizer))
            .build(manager)
            .map_err(|e| GatewayError::Internal(format!("db pool build failed: {e}")))?;

        Ok(Self {
            readers: Arc::new(readers),
            writer: Arc::new(PlMutex::new(writer)),
            metrics: None,
        })
    }

    pub fn with_metrics(mut self, metrics: Option<Metrics>) -> Self {
        self.metrics = metrics;
        self
    }

    pub fn readers_handle(&self) -> Arc<ReaderPool> {
        self.readers.clone()
    }

    pub async fn with_read_tx<F, R>(&self, f: F) -> Result<R, GatewayError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<R, GatewayError> + Send + 'static,
        R: Send + 'static,
    {
        let pool = self.readers.clone();
        let metrics = self.metrics.clone();
        spawn_blocking_db(move || {
            let mut conn = acquire_reader(&pool, &metrics)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let out = f(&tx)?;
            drop(tx);
            Ok(out)
        })
        .await
    }

    pub async fn with_write_tx<F, R>(&self, f: F) -> Result<R, GatewayError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<R, GatewayError> + Send + 'static,
        R: Send + 'static,
    {
        let writer = self.writer.clone();
        let metrics = self.metrics.clone();
        spawn_blocking_db(move || {
            let mut conn = acquire_writer(&writer, &metrics);
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            Ok(out)
        })
        .await
    }

    #[cfg(test)]
    pub(super) fn schema_version_blocking(&self) -> usize {
        let conn = acquire_writer(&self.writer, &self.metrics);
        schema_version_inner(&conn).unwrap_or(0)
    }
}

fn schema_version_inner(conn: &Connection) -> std::result::Result<usize, rusqlite::Error> {
    conn.query_row("SELECT version FROM schema_version", [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|v| v as usize)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(0),
        rusqlite::Error::SqliteFailure(_, Some(ref msg)) if msg.contains("no such table") => Ok(0),
        other => Err(other),
    })
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, GatewayError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Rewrite the database file without the bytes of rows replaced or deleted before
/// `secure_delete` was on. `VACUUM` would build its copy in memory, where
/// `temp_store` puts it, so the copy is a file beside the database.
fn drop_replaced_bytes(conn: &mut Connection) -> Result<(), GatewayError> {
    let Some(path) = conn.path().filter(|path| !path.is_empty()) else {
        return Ok(());
    };
    let copy = format!("{path}.compact");
    let remove = || match std::fs::remove_file(&copy) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(GatewayError::Internal(format!(
            "the database copy {copy} could not be removed: {e}"
        ))),
        _ => Ok(()),
    };
    remove()?;
    let rewritten = conn
        .execute("VACUUM INTO ?1", params![copy])
        .and_then(|_| Connection::open(&copy))
        .and_then(|compact| {
            rusqlite::backup::Backup::new(&compact, conn)?.run_to_completion(
                i32::MAX,
                Duration::ZERO,
                None,
            )
        });
    remove()?;
    Ok(rewritten?)
}

/// Run schema migrations against a writer connection. Called at open time
/// before the reader pool is built so the schema is in place for readers.
fn run_migrations_on_conn(conn: &mut Connection) -> Result<(), GatewayError> {
    register_migration_functions(conn)?;
    // Before the migration, so a start that is cut short repeats it.
    if table_exists(conn, "schema_version")?
        && schema_version_inner(conn)? <= CREDENTIALS_MIGRATION
        && let Err(error) = drop_replaced_bytes(conn)
    {
        // A volume with no room for the copy still gets a working gateway.
        tracing::warn!(
            %error,
            "gateway/db: the database file keeps bytes of replaced rows, which may hold URL credentials; stop the gateway and run VACUUM on the file",
        );
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;

    let current_version = match schema_version_inner(conn) {
        Ok(v) => v,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e.into());
        }
    };

    // Distinguish an expected fresh-bootstrap duplicate from genuine schema
    // drift. The `devices` table must be probed before the migration loop runs,
    // because the initial CREATE batch creates it inside this same transaction.
    // A clean bootstrap (version 0 and the table absent beforehand) will trip
    // "duplicate column name" on the `desired_config` ALTER because the CREATE
    // batch already declares that column — that is benign and shouldn't WARN.
    let fresh_bootstrap = match table_exists(conn, "devices") {
        Ok(exists) => current_version == 0 && !exists,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    };

    for (i, migration) in MIGRATIONS.iter().enumerate() {
        if i >= current_version {
            if let Err(e) = conn.execute_batch(migration) {
                // Why "duplicate column name" is treated as success:
                //
                // The initial CREATE TABLE batch was extended over time to
                // declare `desired_config`, a column a later ALTER TABLE
                // migration also adds — so on a clean bootstrap that ALTER
                // unconditionally trips the duplicate-column error against a
                // freshly-created `devices` table that already has the column.
                // The swallow exists so bootstrap completes and schema_version
                // is bumped past the ALTER. Removing it breaks every fresh
                // install.
                //
                // The log level encodes whether the duplicate is benign:
                // - Fresh bootstrap (version 0, table created in this same
                //   transaction): the dup is expected, so DEBUG keeps clean
                //   starts quiet.
                // - An already-existing schema (table present, or version > 0):
                //   a dup means the version row understates the real schema —
                //   the genuine drift a pre-tracking v0.3.x upgrade could leave
                //   behind — so WARN surfaces it for operators and CI greps.
                let is_dup_column = matches!(
                    &e,
                    rusqlite::Error::SqliteFailure(_, Some(msg))
                        if msg.contains("duplicate column name")
                );
                if !is_dup_column {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(e.into());
                }
                if fresh_bootstrap {
                    tracing::debug!(
                        migration_index = i,
                        "gateway/db: ALTER TABLE column already present on fresh bootstrap (expected — Migration 0 declares it)",
                    );
                } else {
                    tracing::warn!(
                        migration_index = i,
                        current_version,
                        error = %e,
                        "gateway/db: ALTER TABLE skipped — column already present on an existing schema (unexpected schema drift; investigate)",
                    );
                }
            }
            let new_version = (i + 1) as i64;
            if let Err(e) = conn.execute(
                "UPDATE schema_version SET version = ?1",
                params![new_version],
            ) {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.into());
            }
        }
    }

    if let Err(e) = conn.execute_batch("COMMIT") {
        let _ = conn.execute_batch("ROLLBACK");
        return Err(e.into());
    }
    // The write-ahead log holds the pages as they were before the migration.
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    Ok(())
}

#[cfg(test)]
mod tests;
