use crate::models::{DigestObservation, DigestStatus, PollOverride, UpdateStatus, Workload};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef};
use rusqlite::{Connection, Error, OptionalExtension, Result, ToSql};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const DB_FILE: &str = "data.db";

/// Database path chosen once at startup by `init_db_path`.
static DB_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Resolve the database location under `data_dir`, creating the directory.
///
/// Falls back to `data.db` in `cwd_fallback` when `data_dir` cannot be
/// created or written to. When the database moves to a new location that is
/// still empty, an existing `data.db` from `cwd_fallback` is copied over.
pub fn resolve_db_path(data_dir: &Path, cwd_fallback: &Path) -> PathBuf {
    let fallback = cwd_fallback.join(DB_FILE);
    if let Err(err) = check_writable(data_dir) {
        log::warn!(
            "Data directory {} is not usable ({}); using {} instead",
            data_dir.display(),
            err,
            fallback.display()
        );
        return fallback;
    }
    let path = data_dir.join(DB_FILE);
    if path != fallback && !path.exists() && fallback.is_file() {
        match fs::copy(&fallback, &path) {
            Ok(_) => log::info!("Copied database {} to {}", fallback.display(), path.display()),
            Err(err) => log::warn!(
                "Failed to copy database {} to {}: {}",
                fallback.display(),
                path.display(),
                err
            ),
        }
    }
    path
}

fn check_writable(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let probe = dir.join(".slackwatch-write-probe");
    fs::write(&probe, b"")?;
    fs::remove_file(&probe)
}

/// Pick the database path from `data_dir`. Call once at startup.
pub fn init_db_path(data_dir: impl AsRef<Path>) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let path = resolve_db_path(data_dir.as_ref(), &cwd);
    log::info!("Using database {}", path.display());
    if DB_PATH.set(path).is_err() {
        log::warn!("Database path was already set; keeping the first one");
    }
}

fn db_path() -> &'static Path {
    DB_PATH.get().map(PathBuf::as_path).unwrap_or(Path::new(DB_FILE))
}

pub(crate) fn open_db() -> Result<Connection> {
    Connection::open(db_path())
}

pub fn create_table_if_not_exist() -> Result<()> {
    let conn = open_db()?;
    create_tables(&conn)
}

pub(crate) fn create_tables(conn: &Connection) -> Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS workloads (
                   id              INTEGER PRIMARY KEY,
                   name            TEXT NOT NULL,
                   image           TEXT NOT NULL,
                   namespace       TEXT NOT NULL,
                   git_ops_repo    TEXT,
                   include_pattern TEXT,
                   exclude_pattern TEXT,
                   update_available TEXT,
                   current_version TEXT NOT NULL,
                   latest_version  TEXT NOT NULL,
                   last_scanned    TEXT NOT NULL,
                   scan_id        INTEGER,
                   scan_type     TEXT,
                   git_directory   TEXT,
                   scan_exhausted TEXT,
                   regex_error TEXT
                   )",
        [],
    )?;
    // Columns added after the initial schema; existing databases get them
    // appended so `SELECT *` column positions stay stable.
    add_column_if_missing(conn, "workloads", "auto_upgrade", "TEXT")?;
    add_column_if_missing(conn, "workloads", "running_digest", "TEXT")?;
    add_column_if_missing(conn, "workloads", "registry_digest", "TEXT")?;
    add_column_if_missing(conn, "workloads", "digest_status", "TEXT")?;
    add_column_if_missing(conn, "workloads", "digest_changed_at", "TEXT")?;
    add_column_if_missing(conn, "workloads", "digest_policy", "TEXT")?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS auto_upgrades (
                   id           INTEGER PRIMARY KEY,
                   name         TEXT NOT NULL,
                   namespace    TEXT NOT NULL,
                   from_version TEXT NOT NULL,
                   to_version   TEXT NOT NULL,
                   status       TEXT NOT NULL,
                   error        TEXT,
                   created_at   TEXT NOT NULL
                   )",
        [],
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS digest_observations (
                   id              INTEGER PRIMARY KEY,
                   name            TEXT NOT NULL,
                   namespace       TEXT NOT NULL,
                   image           TEXT NOT NULL,
                   digest          TEXT NOT NULL,
                   previous_digest TEXT,
                   running_digest  TEXT,
                   observed_at     TEXT NOT NULL
                   )",
        [],
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS poll_overrides (
                   name             TEXT NOT NULL,
                   namespace        TEXT NOT NULL,
                   interval_minutes INTEGER NOT NULL,
                   expires_at       TEXT,
                   created_at       TEXT NOT NULL,
                   updated_at       TEXT NOT NULL,
                   last_polled_at   TEXT,
                   last_error       TEXT,
                   PRIMARY KEY (name, namespace)
                   )",
        [],
    )?;
    Ok(())
}

fn add_column_if_missing(conn: &Connection, table: &str, column: &str, sql_type: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", table))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|c| c.ok())
        .any(|c| c == column);
    if !exists {
        log::info!("Adding column {} to table {}", column, table);
        conn.execute(&format!("ALTER TABLE {} ADD COLUMN {} {}", table, column, sql_type), [])?;
    }
    Ok(())
}

/// The newest observation (highest id) for this workload and image string.
pub fn latest_digest_observation(
    name: &str,
    namespace: &str,
    image: &str,
) -> Result<Option<DigestObservation>> {
    let conn = open_db()?;
    latest_digest_observation_with(&conn, name, namespace, image)
}

fn latest_digest_observation_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    image: &str,
) -> Result<Option<DigestObservation>> {
    conn.query_row(
        "SELECT digest, previous_digest, running_digest, observed_at
                   FROM digest_observations
                   WHERE name = ?1 AND namespace = ?2 AND image = ?3
                   ORDER BY id DESC LIMIT 1",
        rusqlite::params![name, namespace, image],
        |row| {
            Ok(DigestObservation {
                digest: row.get(0)?,
                previous_digest: row.get(1)?,
                running_digest: row.get(2)?,
                observed_at: row.get(3)?,
            })
        },
    )
    .optional()
}

/// Record one digest observation for this workload and image string.
pub fn record_digest_observation(
    name: &str,
    namespace: &str,
    image: &str,
    observation: &DigestObservation,
) -> Result<()> {
    let conn = open_db()?;
    record_digest_observation_with(&conn, name, namespace, image, observation)
}

fn record_digest_observation_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    image: &str,
    observation: &DigestObservation,
) -> Result<()> {
    conn.execute(
        "INSERT INTO digest_observations
                   (name, namespace, image, digest, previous_digest, running_digest, observed_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            name,
            namespace,
            image,
            observation.digest,
            observation.previous_digest,
            observation.running_digest,
            observation.observed_at,
        ],
    )
    .map(|_| ())
}

/// Read an optional text column; empty strings map back to `None`.
fn read_optional_text(row: &rusqlite::Row, column: &str) -> Option<String> {
    row.get::<_, Option<String>>(column)
        .ok()
        .flatten()
        .filter(|value| !value.is_empty())
}

/// Read the optional `auto_upgrade` column; empty strings are stored for
/// workloads without the annotation and map back to `None`.
fn read_auto_upgrade(row: &rusqlite::Row) -> Option<String> {
    read_optional_text(row, "auto_upgrade")
}

fn read_digest_status(row: &rusqlite::Row) -> DigestStatus {
    read_optional_text(row, "digest_status")
        .and_then(|status| status.parse().ok())
        .unwrap_or_default()
}

fn workload_from_row(row: &rusqlite::Row<'_>) -> Result<Workload> {
    Ok(Workload {
        name: row.get(1)?,
        image: row.get(2)?,
        namespace: row.get(3)?,
        git_ops_repo: row.get(4)?,
        include_pattern: row.get(5)?,
        exclude_pattern: row.get(6)?,
        update_available: row.get(7)?,
        current_version: row.get(8)?,
        latest_version: row.get(9)?,
        last_scanned: row.get(10)?,
        git_directory: row.get(13)?,
        scan_exhausted: row.get(14)?,
        error: row.get(15).ok(),
        auto_upgrade: read_auto_upgrade(row),
        running_digest: read_optional_text(row, "running_digest"),
        registry_digest: read_optional_text(row, "registry_digest"),
        digest_status: read_digest_status(row),
        digest_changed_at: read_optional_text(row, "digest_changed_at"),
        digest_policy: read_optional_text(row, "digest_policy"),
    })
}

pub fn return_workload(name: String, namespace: String) -> Result<Workload> {
    let conn = open_db()?;
    return_workload_with(&conn, &name, &namespace)
}

fn return_workload_with(conn: &Connection, name: &str, namespace: &str) -> Result<Workload> {
    last_stored_workload_with(conn, name, namespace)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

/// The newest stored scan of this workload, or None if it was never scanned.
pub fn last_stored_workload(name: &str, namespace: &str) -> Result<Option<Workload>> {
    let conn = open_db()?;
    last_stored_workload_with(&conn, name, namespace)
}

pub(crate) fn last_stored_workload_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
) -> Result<Option<Workload>> {
    conn.query_row(
        "SELECT * FROM workloads WHERE name = ?1 AND namespace = ?2 ORDER BY id DESC LIMIT 1",
        [name, namespace],
        workload_from_row,
    )
    .optional()
}

pub fn return_all_workloads() -> Result<Vec<Workload>> {
    let conn = open_db()?;
    return_all_workloads_with(&conn)
}

fn return_all_workloads_with(conn: &Connection) -> Result<Vec<Workload>> {
    // The newest row of each workload, keyed by name and namespace.
    let mut stmt = conn.prepare(
        "SELECT * FROM workloads
         WHERE id IN (SELECT MAX(id) FROM workloads GROUP BY name, namespace)
         ORDER BY namespace, name",
    )?;
    let workloads = stmt.query_map([], workload_from_row)?;
    let mut result = Vec::new();
    for workload in workloads {
        result.push(workload?);
    }
    Ok(result)
}

impl ToSql for UpdateStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.to_string().into())
    }
}

impl FromSql for UpdateStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

pub fn get_latest_scan_id() -> std::result::Result<i32, Error> {
    let conn = open_db()?;
    let mut stmt = conn.prepare("SELECT MAX(scan_id) FROM workloads")?;
    let mut scan_id_iter = stmt.query_map([], |row| row.get(0))?;

    if let Some(scan_id_result) = scan_id_iter.next() {
        return scan_id_result.map(|id: Option<i32>| id.unwrap_or(0)); // Handle potential NULL
    }
    Ok(0)
}

pub fn insert_workload(workload: &Workload, scan_id: i32) -> Result<()> {
    let conn = open_db()?;
    insert_workload_with(&conn, workload, scan_id)
}

pub(crate) fn insert_workload_with(conn: &Connection, workload: &Workload, scan_id: i32) -> Result<()> {
    //get scan_id
    conn.execute(
         "INSERT INTO workloads (name, image, namespace, git_ops_repo, include_pattern, exclude_pattern, update_available, current_version, latest_version, last_scanned, scan_id, scan_type, git_directory, scan_exhausted, regex_error, auto_upgrade, running_digest, registry_digest, digest_status, digest_changed_at, digest_policy)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
         [
             &workload.name,
             &workload.image,
             &workload.namespace,
             workload.git_ops_repo.as_deref().unwrap_or_default(),
             workload.include_pattern.as_deref().unwrap_or_default(),
             workload.exclude_pattern.as_deref().unwrap_or_default(),
             &workload.update_available.to_string(),
             &workload.current_version,
             &workload.latest_version,
             &workload.last_scanned,
             &scan_id.to_string(),
             &workload.name,
             workload.git_directory.as_deref().unwrap_or_default(),
             &workload.scan_exhausted.to_string(),
             workload.error.as_deref().unwrap_or(""),
             workload.auto_upgrade.as_deref().unwrap_or_default(),
             workload.running_digest.as_deref().unwrap_or_default(),
             workload.registry_digest.as_deref().unwrap_or_default(),
             &workload.digest_status.to_string(),
             workload.digest_changed_at.as_deref().unwrap_or_default(),
             workload.digest_policy.as_deref().unwrap_or_default(),
         ],
     ).map_err(|e| {
         log::error!("Failed to insert workload into database: {}", e);
         e
     }).map(|_| ())
}

pub const AUTO_UPGRADE_SUCCESS: &str = "success";
pub const AUTO_UPGRADE_FAILED: &str = "failed";

/// Record an auto-upgrade attempt for a workload.
pub fn record_auto_upgrade(
    workload: &Workload,
    to_version: &str,
    status: &str,
    error: Option<&str>,
) -> Result<()> {
    let conn = open_db()?;
    record_auto_upgrade_with(&conn, workload, to_version, status, error)
}

fn record_auto_upgrade_with(
    conn: &Connection,
    workload: &Workload,
    to_version: &str,
    status: &str,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO auto_upgrades (name, namespace, from_version, to_version, status, error, created_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            workload.name,
            workload.namespace,
            workload.current_version,
            to_version,
            status,
            error,
            chrono::Utc::now().to_rfc3339(),
        ],
    )
    .map(|_| ())
}

/// Whether `to_version` was already successfully auto-upgraded for this
/// workload. Used to avoid re-committing the same tag while the GitOps tool
/// has not rolled it out yet, and to respect deliberate rollbacks.
pub fn auto_upgrade_already_applied(name: &str, namespace: &str, to_version: &str) -> Result<bool> {
    let conn = open_db()?;
    auto_upgrade_already_applied_with(&conn, name, namespace, to_version)
}

fn auto_upgrade_already_applied_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    to_version: &str,
) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_upgrades
                   WHERE name = ?1 AND namespace = ?2 AND to_version = ?3 AND status = ?4)",
        [name, namespace, to_version, AUTO_UPGRADE_SUCCESS],
        |row| row.get(0),
    )
}

/// The image of the newest successful digest upgrade of this workload whose
/// image starts with `prefix` (`<repository>:<tag>@`).
pub fn last_applied_image(name: &str, namespace: &str, prefix: &str) -> Result<Option<String>> {
    let conn = open_db()?;
    last_applied_image_with(&conn, name, namespace, prefix)
}

fn last_applied_image_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    prefix: &str,
) -> Result<Option<String>> {
    // `substr` rather than `LIKE`: `_` is common in repository names.
    conn.query_row(
        "SELECT to_version FROM auto_upgrades
                   WHERE name = ?1 AND namespace = ?2 AND status = ?3
                     AND substr(to_version, 1, length(?4)) = ?4
                   ORDER BY id DESC LIMIT 1",
        [name, namespace, AUTO_UPGRADE_SUCCESS, prefix],
        |row| row.get(0),
    )
    .optional()
}

fn poll_override_from_row(row: &rusqlite::Row<'_>) -> Result<PollOverride> {
    Ok(PollOverride {
        name: row.get(0)?,
        namespace: row.get(1)?,
        // A stored value that does not fit is IntegralValueOutOfRange, not a panic.
        interval_minutes: row.get::<_, u32>(2)?,
        expires_at: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        last_polled_at: row.get(6)?,
        last_error: row.get(7)?,
    })
}

/// Every stored override, expired or not, ordered by namespace, then name.
pub fn list_poll_overrides() -> Result<Vec<PollOverride>> {
    let conn = open_db()?;
    list_poll_overrides_with(&conn)
}

pub(crate) fn list_poll_overrides_with(conn: &Connection) -> Result<Vec<PollOverride>> {
    let mut stmt = conn.prepare(
        "SELECT name, namespace, interval_minutes, expires_at, created_at, updated_at,
                   last_polled_at, last_error
                   FROM poll_overrides ORDER BY namespace, name",
    )?;
    let rows = stmt.query_map([], poll_override_from_row)?;
    rows.collect()
}

/// Create the override, or change its interval and expiry. Either way the
/// last poll and the last error are cleared, so the next tick polls it
/// (R1.5, R2.2). Returns the stored row.
pub(crate) fn upsert_poll_override_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    interval_minutes: u32,
    expires_at: Option<&str>,
    now: &str,
) -> Result<PollOverride> {
    conn.execute(
        "INSERT INTO poll_overrides
                   (name, namespace, interval_minutes, expires_at, created_at, updated_at,
                    last_polled_at, last_error)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)
                   ON CONFLICT(name, namespace) DO UPDATE SET
                   interval_minutes = excluded.interval_minutes,
                   expires_at       = excluded.expires_at,
                   updated_at       = excluded.updated_at,
                   last_polled_at   = NULL,
                   last_error       = NULL",
        rusqlite::params![name, namespace, interval_minutes, expires_at, now],
    )?;
    conn.query_row(
        "SELECT name, namespace, interval_minutes, expires_at, created_at, updated_at,
                   last_polled_at, last_error
                   FROM poll_overrides WHERE name = ?1 AND namespace = ?2",
        rusqlite::params![name, namespace],
        poll_override_from_row,
    )
}

/// Remove the override. `true` when a row was deleted.
pub(crate) fn delete_poll_override_with(conn: &Connection, name: &str, namespace: &str) -> Result<bool> {
    conn.execute(
        "DELETE FROM poll_overrides WHERE name = ?1 AND namespace = ?2",
        rusqlite::params![name, namespace],
    )
    .map(|n| n > 0)
}

/// Remove the override only if its expiry is still `expires_at`, so an
/// override the user saved again meanwhile is kept (R4.7). `true` when a row
/// was deleted.
pub fn delete_expired_poll_override(name: &str, namespace: &str, expires_at: &str) -> Result<bool> {
    let conn = open_db()?;
    delete_expired_poll_override_with(&conn, name, namespace, expires_at)
}

fn delete_expired_poll_override_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    expires_at: &str,
) -> Result<bool> {
    conn.execute(
        "DELETE FROM poll_overrides WHERE name = ?1 AND namespace = ?2 AND expires_at = ?3",
        rusqlite::params![name, namespace, expires_at],
    )
    .map(|n| n > 0)
}

/// Record that an override poll finished at `at`, with its error or `None`.
/// Changes nothing when the override was removed meanwhile (R3.3).
pub fn mark_poll_override_polled(name: &str, namespace: &str, at: &str, error: Option<&str>) -> Result<()> {
    let conn = open_db()?;
    mark_poll_override_polled_with(&conn, name, namespace, at, error)
}

fn mark_poll_override_polled_with(
    conn: &Connection,
    name: &str,
    namespace: &str,
    at: &str,
    error: Option<&str>,
) -> Result<()> {
    // An UPDATE, never an upsert: a late poll must not bring a removed override back.
    conn.execute(
        "UPDATE poll_overrides SET last_polled_at = ?3, last_error = ?4
                   WHERE name = ?1 AND namespace = ?2",
        rusqlite::params![name, namespace, at, error],
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: &str = "2026-01-01T10:00:00+00:00";
    const T1: &str = "2026-01-01T11:00:00+00:00";
    const EXP0: &str = "2026-01-01T22:00:00+00:00";
    const EXP1: &str = "2026-01-01T23:00:00+00:00";

    fn poll_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        conn
    }

    #[test]
    fn poll_override_upsert_creates_then_changes_interval_and_expiry() {
        let conn = poll_db();
        let created = upsert_poll_override_with(&conn, "app", "dev", 5, Some(EXP0), T0).unwrap();
        assert_eq!(
            created,
            PollOverride {
                name: "app".to_string(),
                namespace: "dev".to_string(),
                interval_minutes: 5,
                expires_at: Some(EXP0.to_string()),
                created_at: T0.to_string(),
                updated_at: T0.to_string(),
                last_polled_at: None,
                last_error: None,
            }
        );

        let changed = upsert_poll_override_with(&conn, "app", "dev", 30, Some(EXP1), T1).unwrap();
        assert_eq!(changed.interval_minutes, 30);
        assert_eq!(changed.expires_at.as_deref(), Some(EXP1));
        assert_eq!(changed.created_at, T0);
        assert_eq!(changed.updated_at, T1);
        assert_eq!(list_poll_overrides_with(&conn).unwrap(), vec![changed]);
    }

    #[test]
    fn poll_override_upsert_clears_last_poll_and_error() {
        let conn = poll_db();
        upsert_poll_override_with(&conn, "app", "dev", 5, Some(EXP0), T0).unwrap();
        mark_poll_override_polled_with(&conn, "app", "dev", T0, Some("registry down")).unwrap();
        let stored = &list_poll_overrides_with(&conn).unwrap()[0];
        assert_eq!(stored.last_polled_at.as_deref(), Some(T0));
        assert_eq!(stored.last_error.as_deref(), Some("registry down"));

        let saved = upsert_poll_override_with(&conn, "app", "dev", 5, Some(EXP0), T1).unwrap();
        assert_eq!(saved.last_polled_at, None);
        assert_eq!(saved.last_error, None);
    }

    #[test]
    fn poll_override_stores_no_expiry_as_null() {
        let conn = poll_db();
        let saved = upsert_poll_override_with(&conn, "app", "dev", 5, None, T0).unwrap();
        assert_eq!(saved.expires_at, None);
        let is_null: bool = conn
            .query_row(
                "SELECT expires_at IS NULL FROM poll_overrides WHERE name = 'app' AND namespace = 'dev'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(is_null);
    }

    #[test]
    fn poll_overrides_are_listed_by_namespace_then_name() {
        let conn = poll_db();
        for (name, namespace) in [("b", "prod"), ("z", "dev"), ("a", "prod"), ("m", "dev")] {
            upsert_poll_override_with(&conn, name, namespace, 5, None, T0).unwrap();
        }
        let keys: Vec<(String, String)> = list_poll_overrides_with(&conn)
            .unwrap()
            .into_iter()
            .map(|o| (o.namespace, o.name))
            .collect();
        let expected = [("dev", "m"), ("dev", "z"), ("prod", "a"), ("prod", "b")]
            .map(|(ns, n)| (ns.to_string(), n.to_string()));
        assert_eq!(keys, expected);
    }

    #[test]
    fn poll_override_delete_reports_whether_it_existed() {
        let conn = poll_db();
        upsert_poll_override_with(&conn, "app", "dev", 5, None, T0).unwrap();
        // Swapped name and namespace must not match.
        assert!(!delete_poll_override_with(&conn, "dev", "app").unwrap());
        assert!(delete_poll_override_with(&conn, "app", "dev").unwrap());
        assert!(!delete_poll_override_with(&conn, "app", "dev").unwrap());
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn delete_expired_keeps_an_override_saved_again() {
        let conn = poll_db();
        upsert_poll_override_with(&conn, "app", "dev", 5, Some(EXP0), T0).unwrap();
        // Saved again with a new expiry after the poller read EXP0.
        upsert_poll_override_with(&conn, "app", "dev", 5, Some(EXP1), T1).unwrap();
        assert!(!delete_expired_poll_override_with(&conn, "app", "dev", EXP0).unwrap());
        assert_eq!(list_poll_overrides_with(&conn).unwrap().len(), 1);

        assert!(delete_expired_poll_override_with(&conn, "app", "dev", EXP1).unwrap());
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn mark_polled_records_time_and_error() {
        let conn = poll_db();
        upsert_poll_override_with(&conn, "app", "dev", 5, None, T0).unwrap();
        upsert_poll_override_with(&conn, "other", "dev", 5, None, T0).unwrap();

        mark_poll_override_polled_with(&conn, "app", "dev", T0, Some("timeout")).unwrap();
        let list = list_poll_overrides_with(&conn).unwrap();
        assert_eq!(list[0].last_polled_at.as_deref(), Some(T0));
        assert_eq!(list[0].last_error.as_deref(), Some("timeout"));
        assert_eq!(list[1].last_polled_at, None);

        mark_poll_override_polled_with(&conn, "app", "dev", T1, None).unwrap();
        let list = list_poll_overrides_with(&conn).unwrap();
        assert_eq!(list[0].last_polled_at.as_deref(), Some(T1));
        assert_eq!(list[0].last_error, None);
        assert_eq!(list[0].updated_at, T0);
    }

    #[test]
    fn mark_polled_does_not_recreate_a_removed_override() {
        let conn = poll_db();
        upsert_poll_override_with(&conn, "app", "dev", 5, None, T0).unwrap();
        delete_poll_override_with(&conn, "app", "dev").unwrap();
        mark_poll_override_polled_with(&conn, "app", "dev", T1, Some("late")).unwrap();
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn poll_override_out_of_range_interval_is_an_error() {
        let conn = poll_db();
        conn.execute(
            "INSERT INTO poll_overrides (name, namespace, interval_minutes, created_at, updated_at)
                   VALUES ('app', 'dev', 4294967296, ?1, ?1)",
            [T0],
        )
        .unwrap();
        assert!(matches!(
            list_poll_overrides_with(&conn),
            Err(Error::IntegralValueOutOfRange(2, 4_294_967_296))
        ));
    }

    #[test]
    fn resolve_db_path_creates_missing_nested_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("cwd");
        let data_dir = tmp.path().join("a").join("b").join("data");
        let path = resolve_db_path(&data_dir, &cwd);
        assert!(data_dir.is_dir());
        assert_eq!(path, data_dir.join("data.db"));
    }

    #[test]
    fn resolve_db_path_falls_back_when_parent_is_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("cwd");
        let blocker = tmp.path().join("blocker");
        fs::write(&blocker, b"not a dir").unwrap();
        let path = resolve_db_path(&blocker.join("data"), &cwd);
        assert_eq!(path, cwd.join("data.db"));
    }

    #[test]
    fn resolve_db_path_copies_old_db_only_when_new_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        fs::write(cwd.join("data.db"), b"old").unwrap();

        let fresh = tmp.path().join("fresh");
        let path = resolve_db_path(&fresh, &cwd);
        assert_eq!(fs::read(&path).unwrap(), b"old");

        let existing = tmp.path().join("existing");
        fs::create_dir_all(&existing).unwrap();
        fs::write(existing.join("data.db"), b"new").unwrap();
        let path = resolve_db_path(&existing, &cwd);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn rows_survive_reopening_resolved_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = resolve_db_path(&tmp.path().join("data"), &tmp.path().join("cwd"));
        {
            let conn = Connection::open(&path).unwrap();
            create_tables(&conn).unwrap();
            insert_workload_with(&conn, &workload(), 1).unwrap();
        }
        let conn = Connection::open(&path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM workloads", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn poll_overrides_table_is_created_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        create_tables(&conn).unwrap();

        let mut stmt = conn.prepare("PRAGMA table_info(poll_overrides)").unwrap();
        // (name, type, notnull, pk position)
        let columns: Vec<(String, String, bool, i64)> = stmt
            .query_map([], |row| Ok((row.get(1)?, row.get(2)?, row.get(3)?, row.get(5)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let expected = [
            ("name", "TEXT", true, 1),
            ("namespace", "TEXT", true, 2),
            ("interval_minutes", "INTEGER", true, 0),
            ("expires_at", "TEXT", false, 0),
            ("created_at", "TEXT", true, 0),
            ("updated_at", "TEXT", true, 0),
            ("last_polled_at", "TEXT", false, 0),
            ("last_error", "TEXT", false, 0),
        ]
        .map(|(n, t, nn, pk)| (n.to_string(), t.to_string(), nn, pk));
        assert_eq!(columns, expected);
    }

    #[test]
    fn digest_policy_round_trips_through_insert() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        let mut w = workload();
        w.digest_policy = Some("upgrade".to_string());
        insert_workload_with(&conn, &w, 1).unwrap();
        let stored = return_workload_with(&conn, &w.name, &w.namespace).unwrap();
        assert_eq!(stored.digest_policy.as_deref(), Some("upgrade"));

        w.name = "plain".to_string();
        w.digest_policy = None;
        insert_workload_with(&conn, &w, 1).unwrap();
        let stored = return_workload_with(&conn, &w.name, &w.namespace).unwrap();
        assert_eq!(stored.digest_policy, None);
    }

    fn last_applied(conn: &Connection, prefix: &str) -> Option<String> {
        last_applied_image_with(conn, "app", "default", prefix).unwrap()
    }

    #[test]
    fn last_applied_image_returns_newest_success() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        assert_eq!(last_applied(&conn, "example/app:latest@"), None);
        // A, B, then back to A: the newest one counts, not every past one.
        for image in ["example/app:latest@A", "example/app:latest@B", "example/app:latest@A"] {
            record_auto_upgrade_with(&conn, &workload(), image, AUTO_UPGRADE_SUCCESS, None).unwrap();
            assert_eq!(last_applied(&conn, "example/app:latest@").as_deref(), Some(image));
        }
        assert_eq!(
            last_applied_image_with(&conn, "app", "other", "example/app:latest@").unwrap(),
            None
        );
    }

    #[test]
    fn last_applied_image_ignores_failures_versions_and_other_tags() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        let w = workload();
        for (to, status) in [
            ("example/app:latest@A", AUTO_UPGRADE_SUCCESS),
            ("example/app:latest@B", AUTO_UPGRADE_FAILED),
            ("1.3.0", AUTO_UPGRADE_SUCCESS),
            ("example/app:dev@C", AUTO_UPGRADE_SUCCESS),
        ] {
            record_auto_upgrade_with(&conn, &w, to, status, None).unwrap();
        }
        assert_eq!(
            last_applied(&conn, "example/app:latest@").as_deref(),
            Some("example/app:latest@A")
        );
    }

    #[test]
    fn last_applied_image_treats_underscore_literally() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        let other = "example/my-app:latest@A";
        record_auto_upgrade_with(&conn, &workload(), other, AUTO_UPGRADE_SUCCESS, None).unwrap();
        assert_eq!(last_applied(&conn, "example/my_app:latest@"), None);
    }

    fn workload() -> Workload {
        Workload {
            name: "app".to_string(),
            exclude_pattern: None,
            git_ops_repo: Some("repo".to_string()),
            include_pattern: None,
            update_available: UpdateStatus::Available,
            git_directory: None,
            image: "example/app:1.2.3".to_string(),
            last_scanned: "2026-10-25T00:00:00Z".to_string(),
            namespace: "default".to_string(),
            current_version: "1.2.3".to_string(),
            latest_version: "2.0.0".to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: Some("minor".to_string()),
            running_digest: None,
            registry_digest: None,
            digest_status: DigestStatus::Unknown,
            digest_changed_at: None,
            digest_policy: None,
        }
    }

    #[test]
    fn migrates_old_schema_and_reads_auto_upgrade() {
        let conn = Connection::open_in_memory().unwrap();
        // Schema as created by previous releases (no auto_upgrade column).
        conn.execute(
            "CREATE TABLE workloads (
                   id INTEGER PRIMARY KEY, name TEXT NOT NULL, image TEXT NOT NULL,
                   namespace TEXT NOT NULL, git_ops_repo TEXT, include_pattern TEXT,
                   exclude_pattern TEXT, update_available TEXT, current_version TEXT NOT NULL,
                   latest_version TEXT NOT NULL, last_scanned TEXT NOT NULL, scan_id INTEGER,
                   scan_type TEXT, git_directory TEXT, scan_exhausted TEXT, regex_error TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workloads (name, image, namespace, update_available, current_version,
                   latest_version, last_scanned, scan_id, scan_type, scan_exhausted, regex_error)
                   VALUES ('old', 'img', 'default', 'NotAvailable', '1.0.0', '', 'now', 1, 'old', 'False', '')",
            [],
        )
        .unwrap();

        create_tables(&conn).unwrap();
        // Idempotent on an already-migrated database.
        create_tables(&conn).unwrap();

        conn.execute(
            "INSERT INTO workloads (name, image, namespace, update_available, current_version,
                   latest_version, last_scanned, scan_id, scan_type, scan_exhausted, regex_error, auto_upgrade)
                   VALUES ('new', 'img', 'default', 'NotAvailable', '1.0.0', '', 'now', 2, 'new', 'False', '', 'minor')",
            [],
        )
        .unwrap();

        let mut stmt = conn.prepare("SELECT * FROM workloads ORDER BY id").unwrap();
        let policies: Vec<Option<String>> = stmt
            .query_map([], |row| Ok(read_auto_upgrade(row)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(policies, vec![None, Some("minor".to_string())]);
    }

    #[test]
    fn migrates_schema_and_reads_digest_columns() {
        let conn = Connection::open_in_memory().unwrap();
        // Schema as created before the digest columns were added.
        conn.execute(
            "CREATE TABLE workloads (
                   id INTEGER PRIMARY KEY, name TEXT NOT NULL, image TEXT NOT NULL,
                   namespace TEXT NOT NULL, git_ops_repo TEXT, include_pattern TEXT,
                   exclude_pattern TEXT, update_available TEXT, current_version TEXT NOT NULL,
                   latest_version TEXT NOT NULL, last_scanned TEXT NOT NULL, scan_id INTEGER,
                   scan_type TEXT, git_directory TEXT, scan_exhausted TEXT, regex_error TEXT,
                   auto_upgrade TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workloads (name, image, namespace, update_available, current_version,
                   latest_version, last_scanned, scan_id, scan_type, scan_exhausted, regex_error)
                   VALUES ('old', 'img', 'default', 'NotAvailable', '1.0.0', '', 'now', 1,
                           'old', 'False', '')",
            [],
        )
        .unwrap();

        create_tables(&conn).unwrap();
        // Idempotent on an already-migrated database.
        create_tables(&conn).unwrap();

        conn.execute(
            "INSERT INTO workloads (name, image, namespace, update_available, current_version,
                   latest_version, last_scanned, scan_id, scan_type, scan_exhausted, regex_error,
                   running_digest, registry_digest, digest_status, digest_changed_at)
                   VALUES ('empty', 'img', 'default', 'NotAvailable', '1.0.0', '', 'now', 2,
                           'empty', 'False', '', '', '', '', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workloads (name, image, namespace, update_available, current_version,
                   latest_version, last_scanned, scan_id, scan_type, scan_exhausted, regex_error,
                   running_digest, registry_digest, digest_status, digest_changed_at)
                   VALUES ('invalid', 'img', 'default', 'NotAvailable', '1.0.0', '', 'now', 3,
                           'invalid', 'False', '', 'sha256:running', 'sha256:registry',
                           'not-a-status', '2026-10-25T00:00:00Z')",
            [],
        )
        .unwrap();

        let old = return_workload_with(&conn, "old", "default").unwrap();
        assert_eq!(old.running_digest, None);
        assert_eq!(old.registry_digest, None);
        assert_eq!(old.digest_status, DigestStatus::Unknown);
        assert_eq!(old.digest_changed_at, None);
        assert_eq!(old.digest_policy, None);

        let empty = return_workload_with(&conn, "empty", "default").unwrap();
        assert_eq!(empty.running_digest, None);
        assert_eq!(empty.registry_digest, None);
        assert_eq!(empty.digest_status, DigestStatus::Unknown);
        assert_eq!(empty.digest_changed_at, None);

        let invalid = return_workload_with(&conn, "invalid", "default").unwrap();
        assert_eq!(invalid.running_digest.as_deref(), Some("sha256:running"));
        assert_eq!(invalid.registry_digest.as_deref(), Some("sha256:registry"));
        assert_eq!(invalid.digest_status, DigestStatus::Unknown);
        assert_eq!(
            invalid.digest_changed_at.as_deref(),
            Some("2026-10-25T00:00:00Z")
        );
        assert_eq!(invalid.digest_policy, None);
    }

    #[test]
    fn digest_columns_round_trip_through_insert() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();

        let mut workload = workload();
        workload.running_digest = Some("sha256:running".to_string());
        workload.registry_digest = Some("sha256:registry".to_string());
        workload.digest_status = DigestStatus::Changed;
        workload.digest_changed_at = Some("2026-10-25T00:00:00Z".to_string());
        workload.digest_policy = Some("all".to_string());

        insert_workload_with(&conn, &workload, 42).unwrap();

        let stored = return_workload_with(&conn, "app", "default").unwrap();
        assert_eq!(stored.running_digest, workload.running_digest);
        assert_eq!(stored.registry_digest, workload.registry_digest);
        assert_eq!(stored.digest_status, DigestStatus::Changed);
        assert_eq!(stored.digest_changed_at, workload.digest_changed_at);
        assert_eq!(stored.digest_policy.as_deref(), Some("all"));

        let all = return_all_workloads_with(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].running_digest, workload.running_digest);
        assert_eq!(all[0].registry_digest, workload.registry_digest);
        assert_eq!(all[0].digest_status, DigestStatus::Changed);
        assert_eq!(all[0].digest_changed_at, workload.digest_changed_at);
        assert_eq!(all[0].digest_policy.as_deref(), Some("all"));
    }

    fn named(name: &str, namespace: &str, latest_version: &str) -> Workload {
        let mut w = workload();
        w.name = name.to_string();
        w.namespace = namespace.to_string();
        w.latest_version = latest_version.to_string();
        w
    }

    fn listed(conn: &Connection) -> Vec<(String, String, String)> {
        return_all_workloads_with(conn)
            .unwrap()
            .into_iter()
            .map(|w| (w.namespace, w.name, w.latest_version))
            .collect()
    }

    #[test]
    fn workload_list_keeps_same_name_in_other_namespace() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        // Full scan stores both, then a single scan stores ns-a/app again.
        insert_workload_with(&conn, &named("app", "ns-a", "2.0.0"), 1).unwrap();
        insert_workload_with(&conn, &named("app", "ns-b", "2.0.0"), 1).unwrap();
        insert_workload_with(&conn, &named("app", "ns-a", "3.0.0"), 2).unwrap();

        let expected = [("ns-a", "app", "3.0.0"), ("ns-b", "app", "2.0.0")]
            .map(|(ns, n, v)| (ns.to_string(), n.to_string(), v.to_string()));
        assert_eq!(listed(&conn), expected);
    }

    #[test]
    fn workload_list_returns_newest_row_per_workload_in_order() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        for (scan_id, name, namespace, version) in [
            (1, "web", "prod", "1.0.0"),
            (1, "api", "prod", "1.0.0"),
            (1, "web", "dev", "1.0.0"),
            (2, "web", "prod", "1.1.0"),
            (3, "db", "dev", "1.0.0"),
            (4, "web", "prod", "1.2.0"),
            (5, "web", "dev", "1.1.0"),
        ] {
            insert_workload_with(&conn, &named(name, namespace, version), scan_id).unwrap();
        }

        let expected = [
            ("dev", "db", "1.0.0"),
            ("dev", "web", "1.1.0"),
            ("prod", "api", "1.0.0"),
            ("prod", "web", "1.2.0"),
        ]
        .map(|(ns, n, v)| (ns.to_string(), n.to_string(), v.to_string()));
        assert_eq!(listed(&conn), expected);
    }

    fn stored_versions_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        insert_workload_with(&conn, &named("app", "ns-a", "1.0.0"), 1).unwrap();
        insert_workload_with(&conn, &named("app", "ns-a", "2.0.0"), 2).unwrap();
        insert_workload_with(&conn, &named("app", "ns-b", "9.0.0"), 3).unwrap();
        conn
    }

    #[test]
    fn last_stored_workload_returns_newest_row() {
        let conn = stored_versions_db();
        let w = last_stored_workload_with(&conn, "app", "ns-a").unwrap().unwrap();
        assert_eq!(
            (w.namespace.as_str(), w.latest_version.as_str()),
            ("ns-a", "2.0.0")
        );
    }

    #[test]
    fn last_stored_workload_is_none_when_never_scanned() {
        let conn = stored_versions_db();
        assert!(last_stored_workload_with(&conn, "app", "ns-c").unwrap().is_none());
        assert!(last_stored_workload_with(&conn, "other", "ns-a").unwrap().is_none());
    }

    #[test]
    fn return_workload_returns_newest_row() {
        let conn = stored_versions_db();
        let w = return_workload_with(&conn, "app", "ns-a").unwrap();
        assert_eq!(
            (w.namespace.as_str(), w.latest_version.as_str()),
            ("ns-a", "2.0.0")
        );
        assert!(matches!(
            return_workload_with(&conn, "missing", "ns-a"),
            Err(rusqlite::Error::QueryReturnedNoRows)
        ));
    }

    #[test]
    fn only_successful_auto_upgrades_are_deduplicated() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        let w = workload();

        assert!(!auto_upgrade_already_applied_with(&conn, "app", "default", "1.3.0").unwrap());

        record_auto_upgrade_with(&conn, &w, "1.3.0", AUTO_UPGRADE_FAILED, Some("boom")).unwrap();
        assert!(!auto_upgrade_already_applied_with(&conn, "app", "default", "1.3.0").unwrap());

        record_auto_upgrade_with(&conn, &w, "1.3.0", AUTO_UPGRADE_SUCCESS, None).unwrap();
        assert!(auto_upgrade_already_applied_with(&conn, "app", "default", "1.3.0").unwrap());
        assert!(!auto_upgrade_already_applied_with(&conn, "app", "default", "1.4.0").unwrap());
        assert!(!auto_upgrade_already_applied_with(&conn, "app", "other", "1.3.0").unwrap());
    }

    #[test]
    fn latest_digest_observation_is_none_when_empty() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        // Idempotent on an already-created schema.
        create_tables(&conn).unwrap();

        let latest =
            latest_digest_observation_with(&conn, "app", "default", "example/app:1.2.3").unwrap();
        assert_eq!(latest, None);
    }

    #[test]
    fn latest_digest_observation_returns_newest_for_same_image() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();

        let baseline = DigestObservation {
            digest: "sha256:old".to_string(),
            previous_digest: None,
            running_digest: None,
            observed_at: "2026-10-25T00:00:00Z".to_string(),
        };
        record_digest_observation_with(&conn, "app", "default", "example/app:1.2.3", &baseline)
            .unwrap();

        let change = DigestObservation {
            digest: "sha256:new".to_string(),
            previous_digest: Some("sha256:old".to_string()),
            running_digest: Some("sha256:running".to_string()),
            observed_at: "2026-10-26T00:00:00Z".to_string(),
        };
        record_digest_observation_with(&conn, "app", "default", "example/app:1.2.3", &change)
            .unwrap();

        // The highest id wins, and every field round-trips.
        let latest = latest_digest_observation_with(&conn, "app", "default", "example/app:1.2.3")
            .unwrap()
            .unwrap();
        assert_eq!(latest, change);

        // The baseline keeps NULL for both optional digests.
        let (previous_digest, running_digest): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT previous_digest, running_digest FROM digest_observations
                 WHERE digest = ?1",
                ["sha256:old"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(previous_digest, None);
        assert_eq!(running_digest, None);
    }

    #[test]
    fn digest_observations_are_kept_apart_by_workload_and_image() {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();

        let app_default = DigestObservation {
            digest: "sha256:app-default".to_string(),
            previous_digest: Some("sha256:before".to_string()),
            running_digest: Some("sha256:running".to_string()),
            observed_at: "2026-10-25T00:00:00Z".to_string(),
        };
        let other_name = DigestObservation {
            digest: "sha256:other-name".to_string(),
            ..app_default.clone()
        };
        let other_namespace = DigestObservation {
            digest: "sha256:other-namespace".to_string(),
            ..app_default.clone()
        };
        let other_image = DigestObservation {
            digest: "sha256:other-image".to_string(),
            ..app_default.clone()
        };

        record_digest_observation_with(&conn, "app", "default", "example/app:1.2.3", &app_default)
            .unwrap();
        record_digest_observation_with(&conn, "other", "default", "example/app:1.2.3", &other_name)
            .unwrap();
        record_digest_observation_with(
            &conn,
            "app",
            "other",
            "example/app:1.2.3",
            &other_namespace,
        )
        .unwrap();
        record_digest_observation_with(&conn, "app", "default", "example/app:2.0.0", &other_image)
            .unwrap();

        assert_eq!(
            latest_digest_observation_with(&conn, "app", "default", "example/app:1.2.3").unwrap(),
            Some(app_default)
        );
        assert_eq!(
            latest_digest_observation_with(&conn, "other", "default", "example/app:1.2.3").unwrap(),
            Some(other_name)
        );
        assert_eq!(
            latest_digest_observation_with(&conn, "app", "other", "example/app:1.2.3").unwrap(),
            Some(other_namespace)
        );
        assert_eq!(
            latest_digest_observation_with(&conn, "app", "default", "example/app:2.0.0").unwrap(),
            Some(other_image)
        );
    }
}
