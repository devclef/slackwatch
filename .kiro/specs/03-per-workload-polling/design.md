# Design: 03 Per-workload polling

## Overview

A new background loop, the poller, runs beside the cron scheduler. Every 15
seconds it reads the stored overrides, removes the expired ones, picks the due
ones, and scans each with the same single-workload scan as the Refresh button.
The UI reads and writes overrides through three new routes.

    main.rs
     ├─ run_scheduler            (unchanged: full scans on system.schedule)
     ├─ run_poll_overrides       (new: every POLL_TICK)
     │    └─ poll_tick
     │         ├─ list_poll_overrides()                       SQLite
     │         ├─ expired_overrides(…, now) ─▶ delete_expired_poll_override
     │         ├─ poll_overrides_enabled()?                    no → return
     │         ├─ due_overrides(…, now, full_scan_running)
     │         └─ run_due: one at a time, each in its own task
     │              ├─ poll_single_workload(name, namespace, max_pages)
     │              │    └─ scan_found_workload(…, UpdateNotice::NewSince(previous))
     │              └─ mark_poll_override_polled(…, now, error)
     └─ start_api_server
          ├─ GET    /api/poll-overrides
          ├─ PUT    /api/poll-overrides/{namespace}/{name}
          └─ DELETE /api/poll-overrides/{namespace}/{name}

    Home ─ getPollOverrides() ─▶ WorkloadCard ─▶ PollOverrideControl
                                                  ├─ setPollOverride()
                                                  └─ removePollOverride()

| Piece | File | Task |
|---|---|---|
| `PollOverride` | `src/models/mod.rs` | 1 |
| `poll_overrides` table and functions | `src/database/client.rs` | 1 |
| Workload list fix, `return_workload` fix, `last_stored_workload` | `src/database/client.rs` | 2 |
| `poll_overrides_enabled` setting | `src/config.rs` | 3 |
| Limits, validation, expiry, `due_overrides`, `run_due` | `src/services/poll_override.rs` (new) | 3 |
| `UpdateNotice`, `is_new_update`, `poll_single_workload` | `src/services/workloads.rs` | 4 |
| `poll_tick`, `run_poll_overrides`, spawn | `src/services/poll_override.rs`, `src/main.rs` | 5 |
| Routes and handlers | `src/api.rs` | 6 |
| Types, API client, interval and expiry helpers | `frontend/src/types.ts`, `frontend/src/api.ts`, `frontend/src/pollInterval.ts` (new) | 7 |
| `PollOverrideControl`, card and Home wiring, CSS | `frontend/src/components/*`, `frontend/public/style.css` | 8 |
| Docs | `docs/workload_polling.md` (new), `docs/SUMMARY.md`, `docs/configuration.md`, `README.md` | 9 |

No new crate and no new npm package. `CLAUDE.md` was updated with the spec, so
no task touches it.

### Decisions

**An interval, not a cron expression.** The user's question is "how often",
and an interval is one number to pick in a dropdown and to validate against a
floor. A cron per workload would need a second editor and a rule for "too
often".

**Additive, not a replacement.** The workload stays in every full scan, so
removing the override restores the old behaviour exactly, and no full-scan
code has to know about overrides.

**Expiry by default.** Faster polling is for a workload under active work,
and a forgotten 1-minute override costs registry calls and scan rows forever.
A default of 12 hours covers a working day. The user can pick another time or
none.

**An absolute expiry time, counted from saving.** The row stores `expires_at`,
not a duration, so a restart does not extend it. Saving again sets a new
expiry; that is also how to extend an override, with no separate button.

**An expired override is deleted.** Expiry means "back to the default
schedule", which is exactly what removal does. There is no third "expired"
state for the UI or the API to handle.

**Fixed delay, not fixed rate.** The next poll is due one interval after the
previous one finished. A scan of a large tag list can take longer than a
minute; with a fixed rate the polls would pile up.

**One poll at a time, never during a full scan.** This bounds the extra load
on registries and on the cluster API to one workload at a time, and keeps the
override polls out of the full scan's rate-limit budget.

**Stored in SQLite, not in memory.** Overrides, their expiry and their last
poll survive a restart. The table is separate from `workloads`, which is scan
history.

**A separate endpoint, not a field on `Workload`.** `Workload` is built in
many places (scan, error path, pod discovery, test fixtures). A separate list
keeps those untouched and lets the UI degrade on its own when it fails (R9.6).

**Notify only new updates on override polls.** Without this, a 1-minute
override on a workload with an update available sends an ntfy message every
minute. Full scans keep notifying as today (R6.3).

**No CORS change.** The SPA calls the API on its own origin, and the Vite dev
server proxies `/api`. Adding `PUT` and `DELETE` to `allow_methods` would only
widen what other origins can do.

## Types

In `src/models/mod.rs`:

```rust
/// A per-workload polling interval set from the UI. One row of `poll_overrides`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PollOverride {
    pub name: String,
    pub namespace: String,
    /// Whole minutes between the end of one override poll and the start of the next.
    pub interval_minutes: u32,
    /// RFC 3339 time at which the override is removed by itself; `None` for no expiry.
    pub expires_at: Option<String>,
    /// RFC 3339, set once when the override is first created.
    pub created_at: String,
    /// RFC 3339, set on every create or change.
    pub updated_at: String,
    /// RFC 3339 time the last override poll finished; `None` until the first one.
    pub last_polled_at: Option<String>,
    /// Why the last override poll failed; `None` after a success.
    pub last_error: Option<String>,
}
```

Its JSON is the field names as written, for example:

```json
{
  "name": "app",
  "namespace": "dev",
  "interval_minutes": 5,
  "expires_at": "2026-01-01T22:00:00+00:00",
  "created_at": "2026-01-01T10:00:00+00:00",
  "updated_at": "2026-01-01T10:00:00+00:00",
  "last_polled_at": "2026-01-01T10:00:12+00:00",
  "last_error": null
}
```

**Argument order.** Every new Rust function takes `name` before `namespace`,
as the existing database functions do. Only the URL puts the namespace first:
`/api/poll-overrides/{namespace}/{name}`. Swapping them is the easiest bug to
make here, and the API tests use different values for the two to catch it.

**Times.** Every stored time is written with `chrono::Utc` and
`to_rfc3339()`. Times are compared in Rust after parsing, never as strings in
SQL.

## R1–R4 Storage

In `src/database/client.rs`.

### Table

`create_tables` gains, after `digest_observations`:

```sql
CREATE TABLE IF NOT EXISTS poll_overrides (
    name             TEXT NOT NULL,
    namespace        TEXT NOT NULL,
    interval_minutes INTEGER NOT NULL,
    expires_at       TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    last_polled_at   TEXT,
    last_error       TEXT,
    PRIMARY KEY (name, namespace)
)
```

`create_tables` and `insert_workload_with` become `pub(crate)` so the API
tests (task 6) can build an in-memory database. Nothing else about them
changes.

### Functions

Every value is a bound parameter. Each function with a `_with` twin opens
`data.db` and calls the twin, like the existing ones. Twins are `pub(crate)`
because `src/api.rs` uses them with its own connection.

```rust
/// Every stored override, expired or not, ordered by namespace, then name.
pub fn list_poll_overrides() -> Result<Vec<PollOverride>>
pub(crate) fn list_poll_overrides_with(conn: &Connection) -> Result<Vec<PollOverride>>
```

```sql
SELECT name, namespace, interval_minutes, expires_at, created_at, updated_at,
       last_polled_at, last_error
FROM poll_overrides ORDER BY namespace, name
```

```rust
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
) -> Result<PollOverride>
```

```sql
INSERT INTO poll_overrides
    (name, namespace, interval_minutes, expires_at, created_at, updated_at,
     last_polled_at, last_error)
VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, NULL)
ON CONFLICT(name, namespace) DO UPDATE SET
    interval_minutes = excluded.interval_minutes,
    expires_at       = excluded.expires_at,
    updated_at       = excluded.updated_at,
    last_polled_at   = NULL,
    last_error       = NULL
```

followed by a `SELECT` of the row. `created_at` is never updated (R2.1). The
bundled SQLite supports `ON CONFLICT … DO UPDATE`.

```rust
/// Remove the override. `true` when a row was deleted.
pub(crate) fn delete_poll_override_with(conn: &Connection, name: &str, namespace: &str) -> Result<bool>
```

```rust
/// Remove the override only if its expiry is still `expires_at`, so an
/// override the user saved again meanwhile is kept (R4.7). `true` when a row
/// was deleted.
pub fn delete_expired_poll_override(name: &str, namespace: &str, expires_at: &str) -> Result<bool>
fn delete_expired_poll_override_with(conn: &Connection, name: &str, namespace: &str, expires_at: &str) -> Result<bool>
```

```sql
DELETE FROM poll_overrides WHERE name = ?1 AND namespace = ?2 AND expires_at = ?3
```

```rust
/// Record that an override poll finished at `at`, with its error or `None`.
/// Changes nothing when the override was removed meanwhile (R3.3).
pub fn mark_poll_override_polled(name: &str, namespace: &str, at: &str, error: Option<&str>) -> Result<()>
fn mark_poll_override_polled_with(conn: &Connection, name: &str, namespace: &str, at: &str, error: Option<&str>) -> Result<()>
```

```sql
UPDATE poll_overrides SET last_polled_at = ?3, last_error = ?4
WHERE name = ?1 AND namespace = ?2
```

It must be an `UPDATE`, never an upsert: a poll that finishes after the
override was removed or expired must not create it again.

Read `interval_minutes` as `u32` with `row.get`; a stored value that does not
fit is a `rusqlite::Error::IntegralValueOutOfRange`, not a panic.

## R10 Stored workloads

### The list

`return_all_workloads_with` today groups by `scan_type`, which holds the
workload **name** only, and keeps the rows of the highest `scan_id` per name.
A single-workload scan gets a new `scan_id`, so its row wins for every
workload of that name and hides the same name in other namespaces.

Replace its query with:

```sql
SELECT * FROM workloads
WHERE id IN (SELECT MAX(id) FROM workloads GROUP BY name, namespace)
ORDER BY namespace, name
```

Rows are only ever inserted, in scan order, so the highest `id` of a key is
its newest scan. The order keeps the cards in place while overrides store new
rows. Rows are still read with `workload_from_row`.

### One workload

```rust
/// The newest stored scan of this workload, or `None` if it was never scanned.
pub fn last_stored_workload(name: &str, namespace: &str) -> Result<Option<Workload>>
pub(crate) fn last_stored_workload_with(conn: &Connection, name: &str, namespace: &str) -> Result<Option<Workload>>
```

```sql
SELECT * FROM workloads WHERE name = ?1 AND namespace = ?2 ORDER BY id DESC LIMIT 1
```

`return_workload_with` keeps its signature and its
`QueryReturnedNoRows` error, and becomes
`last_stored_workload_with(…)?.ok_or(rusqlite::Error::QueryReturnedNoRows)`
(R10.2). Its existing tests store one row per name, so they pass unchanged.

## R7 The switch

In `src/config.rs`, on `System`, after `digest_check_enabled`:

```rust
/// Master switch for per-workload polling overrides set from the UI.
#[serde(default = "default_poll_overrides_enabled")]
pub poll_overrides_enabled: bool,
```

`default_poll_overrides_enabled()` returns `true`, and `System::default()` uses
it. Overridable as `SLACKWATCH_SYSTEM.POLL_OVERRIDES_ENABLED`. It is
serialised by `GET /api/settings` like the other switches.

## R4–R5 Polling logic

New file `src/services/poll_override.rs`, declared in `src/services/mod.rs`.
Task 3 adds everything in this section except `poll_tick` and
`run_poll_overrides`, which task 5 adds.

### Limits

```rust
pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 1440;
pub const MIN_EXPIRY_HOURS: u32 = 1;
pub const MAX_EXPIRY_HOURS: u32 = 720;
/// Expiry of an override saved without `expires_in_hours`.
pub const DEFAULT_EXPIRY_HOURS: u32 = 12;
/// How often the poller looks for due and expired overrides.
pub const POLL_TICK: std::time::Duration = std::time::Duration::from_secs(15);
```

### Validation

```rust
/// Whether `value` can be a Kubernetes namespace or container name: 1 to 253
/// characters of `a-z`, `0-9`, `-` and `.`, starting and ending with a letter
/// or digit.
pub fn valid_k8s_name(value: &str) -> bool
```

Pure, no regex needed. Accepts `app`, `my-app.v2`, `a`. Rejects ``, `App`,
`-app`, `app-`, `a/b`, `a%2Fb`, `a b`, and 254 characters.

```rust
/// A validated PUT body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverrideRequest {
    pub interval_minutes: u32,
    /// `None` for no expiry.
    pub expires_in_hours: Option<u32>,
}

/// Read a body like `{"interval_minutes": 5, "expires_in_hours": 12}`.
pub fn parse_override_request(body: &[u8]) -> Result<OverrideRequest, String>
```

Checked in this order; the first failure is returned:

| Body | Result |
|---|---|
| not JSON, or JSON that is not an object | `Err("request body must be JSON like {\"interval_minutes\": 5, \"expires_in_hours\": 12}")` |
| `interval_minutes` missing, `null`, a string, negative, or not a whole number (`5.5`, `5.0`) | `Err("interval_minutes must be a whole number of minutes")` |
| `interval_minutes` below 1 or above 1440 | `Err("interval_minutes must be between 1 and 1440")` |
| `expires_in_hours` absent | `expires_in_hours: Some(12)` |
| `expires_in_hours` is `null` | `expires_in_hours: None` |
| `expires_in_hours` a string, negative, or not a whole number | `Err("expires_in_hours must be a whole number of hours, or null for no expiry")` |
| `expires_in_hours` below 1 or above 720 | `Err("expires_in_hours must be between 1 and 720, or null for no expiry")` |

Read numbers with `serde_json::Value::as_u64`, which returns `None` for floats
and negatives. Tell "absent" from `null` with `Map::get` (`None` versus
`Some(Value::Null)`). Build the range messages from the constants. Extra
fields are ignored.

### Expiry

```rust
/// The expiry time of an override saved at `now`, as RFC 3339; `None` for no expiry.
pub fn expires_at_for(now: chrono::DateTime<chrono::Utc>, expires_in_hours: Option<u32>) -> Option<String>

/// Whether `o` has expired at `now`. No expiry → `false`. An expiry that does
/// not parse as RFC 3339 → `true`, so a bad value ends polling rather than
/// keeping it forever. The boundary counts as expired.
pub fn is_expired(o: &PollOverride, now: chrono::DateTime<chrono::Utc>) -> bool

/// The overrides that have expired at `now`, in the input order.
pub fn expired_overrides(overrides: &[PollOverride], now: chrono::DateTime<chrono::Utc>) -> Vec<PollOverride>
```

All pure.

### Global switch, read with a fallback

```rust
/// `system.poll_overrides_enabled`, or `true` when the settings cannot be
/// loaded, so a broken config file behaves like the other switches.
pub fn poll_overrides_enabled() -> bool
```

Same shape as `digest_check_enabled()` in `src/services/workloads.rs`, with a
`log::warn!` on the fallback.

### Which overrides are due

```rust
/// The overrides due at `now`, most overdue first. Empty while a full scan
/// runs (R5.3). An expired override is never due (R4.4).
pub fn due_overrides(
    overrides: &[PollOverride],
    now: chrono::DateTime<chrono::Utc>,
    full_scan_running: bool,
) -> Vec<PollOverride>
```

1. `full_scan_running` → empty.
2. Skip every override for which `is_expired(o, now)`.
3. The interval is `interval_minutes` clamped to `MIN..=MAX`, so a bad stored
   value can neither poll in a tight loop nor never.
4. `last_polled_at` that is `None` or does not parse as RFC 3339 → due, with
   no due time.
5. Otherwise due when `last_polled_at + interval <= now`. The boundary counts
   as due.
6. Sort by due time ascending, with "no due time" first, then namespace, then
   name.

Pure: no clock, no I/O.

### Running the due polls

```rust
/// Run `poll` for each override in turn, each in its own task so a panic
/// cannot stop the poller (R5.4). Before each poll, stop if `should_stop`
/// says a full scan has started. After each poll, call `record` with the
/// override and its error, or `None` on success.
pub(crate) async fn run_due<P, Fut, S, R>(
    due: Vec<PollOverride>,
    poll: P,
    should_stop: S,
    mut record: R,
) where
    P: Fn(PollOverride) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    S: Fn() -> bool,
    R: FnMut(&PollOverride, Option<String>),
```

- `tokio::spawn(poll(o.clone())).await`:
  `Ok(Ok(()))` → `None`, `Ok(Err(e))` → `Some(e)`,
  `Err(_)` → `Some("poll panicked".to_string())`.
- Log `log::info!("Polling {}/{} (every {} min)", namespace, name, interval)`
  before, and `log::warn!("Poll of {}/{} failed: {}", namespace, name, e)` on
  failure.
- Overrides skipped by `should_stop` are not passed to `record`, so they stay
  due and run after the full scan.

The spawn matters: `store_scan` in `src/services/workloads.rs` panics when the
insert fails, and a panic in the poller's own task would end the loop for
good. Do not change `store_scan` in this spec.

### The loop (task 5)

```rust
/// One poller tick. Never panics; every failure is logged.
async fn poll_tick()

/// Runs forever, one `poll_tick` every `POLL_TICK`. Spawned by `main`.
pub async fn run_poll_overrides()
```

`poll_tick`, with `now = chrono::Utc::now()` taken once at the start:

1. `list_poll_overrides()`; on error
   `log::error!("Could not read polling overrides: {}", e)` and return.
2. For each of `expired_overrides(&overrides, now)`:
   `delete_expired_poll_override(&o.name, &o.namespace, expires_at)` with the
   `expires_at` read in step 1. When it returns `true`, log
   `log::info!("Polling override for {}/{} expired; back to the default schedule", namespace, name)`.
   A database error is logged with `log::error!`. This step runs whatever the
   switch says (R4.6).
3. `poll_overrides_enabled()` is `false` → return (R7.2, R7.3).
4. `due_overrides(&overrides, now, RefreshState::global().status().running)`.
   Nothing due → return. Step 2 of `due_overrides` already leaves out the
   overrides just deleted.
5. `max_pages` from `Settings::new()`, falling back to
   `DEFAULT_REGISTRY_MAX_PAGES` with a `log::warn!`, as
   `load_registry_max_pages` in `src/api.rs` does.
6. `run_due` with
   - `poll`: `move |o| async move { poll_single_workload(&o.name, &o.namespace, max_pages).await }`
   - `should_stop`: `|| RefreshState::global().status().running`
   - `record`: `mark_poll_override_polled(&o.name, &o.namespace, &chrono::Utc::now().to_rfc3339(), error.as_deref())`,
     logging a database error with `log::error!`.

The finish time is read in `record`, after the poll, which gives the fixed
delay of R5.2. An override that expires while later polls of the same tick
run is still polled in that tick, at most once; R4.4's "within one tick"
covers it.

`run_poll_overrides` logs `Polling override loop started`, then loops:
`tokio::time::sleep(POLL_TICK).await; poll_tick().await;`.

In `src/main.rs`, after the scheduler is spawned:

```rust
// Start the per-workload polling overrides in a separate task
tokio::task::spawn(services::poll_override::run_poll_overrides());
```

`poll_tick` and `run_poll_overrides` need the cluster and `data.db`, so they
have no unit test. Their decisions are in `expired_overrides`,
`due_overrides` and `run_due`.

## R5–R6 The single-workload scan

In `src/services/workloads.rs`.

```rust
/// Which "Update Available" entries a scan sends.
pub(crate) enum UpdateNotice {
    /// Every workload with an update: full scans, Refresh, ntfy re-scans.
    All,
    /// Only an update that is new since this stored scan of the same workload.
    /// Used for the one-workload override poll.
    NewSince(Option<Workload>),
}

impl UpdateNotice {
    fn includes(&self, workload: &Workload) -> bool
}

/// Whether `current` has an update the user was not told about by the scan
/// stored before it (R6.1).
pub(crate) fn is_new_update(current: &Workload, previous: Option<&Workload>) -> bool
```

`is_new_update`:

| `current.update_available` | `previous` | Result |
|---|---|---|
| `NotAvailable` | any | `false` |
| `Available` | `None` | `true` |
| `Available` | `update_available` is `NotAvailable` | `true` |
| `Available` | `latest_version` differs | `true` |
| `Available` | same `latest_version`, `Available` | `false` |

`includes`: `All` → `true`; `NewSince(p)` → `is_new_update(workload, p.as_ref())`.

The scan:

```rust
/// Scan one workload already read from the cluster, store it, and finish as
/// `notice` says.
async fn scan_found_workload(workload: Workload, max_pages: usize, notice: UpdateNotice) -> Result<(), String>

/// An override poll of `namespace`/`name`: read the stored scan, read the pod,
/// then scan as Refresh does but notify only a new update.
pub async fn poll_single_workload(name: &str, namespace: &str, max_pages: usize) -> Result<(), String>
```

- `scan_found_workload` holds the body of today's `update_single_workload`
  after `find_specific_workload`, from the `scan_id` to `finish_scan`.
- `update_single_workload` keeps its signature and behaviour:
  `find_specific_workload`, then `scan_found_workload(workload, max_pages, UpdateNotice::All)`.
- `poll_single_workload`:
  1. `last_stored_workload(name, namespace)`; an error is
     `Err(format!("could not read the last scan of {namespace}/{name}: {e}"))`.
  2. `find_specific_workload(name, namespace)`; an error is
     `Err(e.to_string())`.
  3. `scan_found_workload(workload, max_pages, UpdateNotice::NewSince(previous))`.
- `finish_scan` gains a last parameter `notice: &UpdateNotice`. The only
  change in its body is the update test:
  `if workload.update_available == UpdateStatus::Available && notice.includes(&workload)`.
  `fetch_and_update_all_watched` passes `&UpdateNotice::All`.

Auto-upgrades, the auto-upgrade-to-latest skip and the digest notification
are untouched (R6.2): `auto_upgrades` and `digest_observations` already make
each commit and each digest change happen once.

## R8 API

In `src/api.rs`.

### Routes

```rust
/// /api/poll-overrides, nothing below it, any method.
fn poll_overrides_list_path() -> impl Filter<Extract = (), Error = Rejection> + Clone

/// /api/poll-overrides/{namespace}/{name}, nothing below it, any method.
fn poll_override_item_path() -> impl Filter<Extract = (String, String), Error = Rejection> + Clone
```

Build them with `warp::path("api")`, `warp::path("poll-overrides")`,
`warp::path::param::<String>()` and `warp::path::end()`, like
`refresh_all_path`. The routes add the method:

| Route | Filter |
|---|---|
| list | `poll_overrides_list_path().and(warp::get())` |
| set | `poll_override_item_path().and(warp::put()).and(warp::body::content_length_limit(1024)).and(warp::body::bytes())` |
| remove | `poll_override_item_path().and(warp::delete())` |

Add the three to `routes` before `static_files`. Leave `cors()` as it is
(R8.6).

### Handlers

The logic is in functions that take a connection and the time, so tests can
use `Connection::open_in_memory()` and a fixed time. Each returns a status and
an optional JSON body (`None` means an empty body).

```rust
type ApiReply = (warp::http::StatusCode, Option<serde_json::Value>);

fn list_poll_overrides_reply(conn: &Connection, enabled: bool, now: chrono::DateTime<chrono::Utc>) -> ApiReply
fn put_poll_override_reply(conn: &Connection, enabled: bool, namespace: &str, name: &str, body: &[u8], now: chrono::DateTime<chrono::Utc>) -> ApiReply
fn delete_poll_override_reply(conn: &Connection, namespace: &str, name: &str) -> ApiReply
```

The warp handlers open `Connection::open("data.db")` (failure: 500
`failed to open the database: <e>`), read `poll_overrides_enabled()` and
`chrono::Utc::now()`, call the function, and turn the pair into a reply with
`warp::reply::with_status(warp::reply::json(&body), status)`, or with
`warp::reply()` when the body is `None`. Errors are `{"error": "<text>"}`.

**GET** → 200, leaving out every override for which `is_expired(o, now)`
(R4.5):

```json
{
  "enabled": true,
  "min_minutes": 1,
  "max_minutes": 1440,
  "default_expiry_hours": 12,
  "min_expiry_hours": 1,
  "max_expiry_hours": 720,
  "overrides": [ … ]
}
```

A database error is 500 `failed to list polling overrides: <e>`.

**PUT**, checked in this order:

| # | Check | Reply |
|---|---|---|
| 1 | `valid_k8s_name` fails for the namespace or the name | 400 `invalid namespace or workload name` |
| 2 | `enabled` is `false` | 409 `per-workload polling is disabled (system.poll_overrides_enabled = false)` |
| 3 | `parse_override_request(body)` fails | 400 with its message |
| 4 | `last_stored_workload_with` is `None` | 404 `no scanned workload <namespace>/<name>` |
| 5 | `upsert_poll_override_with(conn, name, namespace, interval, expires_at_for(now, hours).as_deref(), &now.to_rfc3339())` | 200 with the override |

A database error in 4 or 5 is 500 `failed to save the polling override: <e>`.

**DELETE**:

| # | Check | Reply |
|---|---|---|
| 1 | `valid_k8s_name` fails | 400 `invalid namespace or workload name` |
| 2 | `delete_poll_override_with` | 204, empty body, whether or not a row existed |

A database error is 500 `failed to remove the polling override: <e>`. The
switch does not apply to DELETE (R7.2).

## R9 Frontend

### Types (`frontend/src/types.ts`)

```ts
/** A per-workload polling interval, from /api/poll-overrides. */
export interface PollOverride {
  name: string;
  namespace: string;
  interval_minutes: number;
  /** RFC 3339; null for no expiry. */
  expires_at: string | null;
  created_at: string;
  updated_at: string;
  last_polled_at: string | null;
  last_error: string | null;
}

/** GET /api/poll-overrides. */
export interface PollOverrides {
  enabled: boolean;
  min_minutes: number;
  max_minutes: number;
  default_expiry_hours: number;
  min_expiry_hours: number;
  max_expiry_hours: number;
  overrides: PollOverride[];
}
```

### API client (`frontend/src/api.ts`)

Each uses the existing `request` helper, so an HTTP error throws an `Error`
whose message is the API's `{error}` text.

```ts
const pollOverrideUrl = (namespace: string, name: string): string =>
  `${API_URL}/poll-overrides/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`;

/** The polling switch, the allowed ranges and every override that has not expired. */
getPollOverrides: async (): Promise<PollOverrides>
/** Creates or changes the override of one workload and returns it. `null` hours means no expiry. */
setPollOverride: async (namespace: string, name: string, intervalMinutes: number, expiresInHours: number | null): Promise<PollOverride>
/** Removes the override of one workload; succeeds when there was none. */
removePollOverride: async (namespace: string, name: string): Promise<void>
```

- `getPollOverrides`: `axios.get('/api/poll-overrides')`, `throwIfErrorBody`,
  then throw `Unexpected response from /api/poll-overrides` unless the body is
  an object whose `overrides` is an array.
- `setPollOverride`:
  `axios.put(pollOverrideUrl(…), { interval_minutes: intervalMinutes, expires_in_hours: expiresInHours })`,
  then `throwIfErrorBody`. It always sends `expires_in_hours`, `null`
  included, so the server default is never applied by accident.
- `removePollOverride`: `axios.delete(pollOverrideUrl(…))`.

### Helpers (`frontend/src/pollInterval.ts`, new)

```ts
export const POLL_PRESETS_MINUTES: readonly number[] = [1, 5, 15, 30, 60];
/** Selected when the user sets a new override. */
export const DEFAULT_NEW_INTERVAL_MINUTES = 5;
export const EXPIRY_PRESETS_HOURS: readonly number[] = [1, 4, 12, 24, 72, 168];
/** Selected for a new override, and when changing one that has an expiry. */
export const DEFAULT_EXPIRY_HOURS = 12;

/** `1 min`, `5 min`, `1 h`, `1 h 30 min`, `24 h`. */
export const formatInterval = (minutes: number): string;

/** `1 h`, `12 h`, `24 h`, `3 days`, `7 days`. */
export const formatHours = (hours: number): string;

/** An RFC 3339 time as `YYYY-MM-DD HH:MM UTC`; the input unchanged when it does not parse. */
export const formatUtc = (iso: string): string;

export type WholeNumberInput = { ok: true; value: number } | { ok: false; error: string };

/** A custom number typed by the user. */
export const parseWholeNumberInput = (
  text: string, min: number, max: number, unit: 'minutes' | 'hours',
): WholeNumberInput;
```

- `formatInterval`: below 60 → `N min`; a multiple of 60 → `H h`; otherwise
  `H h M min`.
- `formatHours`: a multiple of 24 that is 48 or more → `D days`; otherwise
  `H h`.
- `formatUtc`: `new Date(iso)`; when its time is `NaN` return `iso`; otherwise
  build from `toISOString()`, giving `2026-01-01 10:42 UTC` for
  `2026-01-01T10:42:59.123+00:00` and for `2026-01-01T12:42:59+02:00`.
- `parseWholeNumberInput`: trim; it must match `/^\d+$/` and be from `min` to
  `max`; otherwise
  `{ ok: false, error: 'Enter a whole number of <unit> from <min> to <max>' }`.

### The control (`frontend/src/components/PollOverrideControl.tsx`, new)

```ts
export interface PollOverrideControlProps {
  namespace: string;
  name: string;
  /** The workload's override, or null for the default schedule. */
  override: PollOverride | null;
  /** The response of GET /api/poll-overrides, for the switch and the ranges. */
  limits: Omit<PollOverrides, 'overrides'>;
  /** Called after a successful save or removal, to reload the overrides. */
  onChange: () => void;
}
```

Everything is inside `<div className="poll-override">`. Exact texts and
classes:

**View, no override**

- `<span className="poll-override-default">Polling: default schedule</span>`
- When `limits.enabled`:
  `<button className="poll-override-edit">Poll more often</button>`. When
  not, no button.

**View, with an override**

- `<span className="poll-override-active">Polling every {formatInterval(n)}</span>`
- `<span className="poll-override-expiry">` with `Until {formatUtc(expires_at)}`,
  or `No expiry` when `expires_at` is `null`.
- When `last_polled_at` is set:
  `<span className="poll-override-last">Last polled {formatUtc(t)}</span>`
- When not `limits.enabled`:
  `<span className="poll-override-paused">Paused: per-workload polling is disabled in the config</span>`
- When `last_error` is set:
  `<div className="poll-override-last-error">Last poll failed: {last_error}</div>`
- When `limits.enabled`: `<button className="poll-override-edit">Change</button>`
- Always: `<button className="poll-override-remove">Use default schedule</button>`

**Edit** (after "Poll more often" or "Change")

- Interval: `<select aria-label="Polling interval">` with one option per
  `POLL_PRESETS_MINUTES`, value `String(n)`, text `Every {formatInterval(n)}`,
  and a last option value `custom`, text `Custom`. With `custom`:
  `<input type="number" aria-label="Interval in minutes" min={limits.min_minutes} max={limits.max_minutes} step={1}>`.
- Expiry: `<select aria-label="Return to default schedule after">` with one
  option per `EXPIRY_PRESETS_HOURS`, value `String(h)`, text `formatHours(h)`,
  then value `never`, text `Never`, then value `custom`, text `Custom`. With
  `custom`:
  `<input type="number" aria-label="Hours until default schedule" min={limits.min_expiry_hours} max={limits.max_expiry_hours} step={1}>`.
- `<span className="poll-override-hint">The time counts from when you save.</span>`
- `<button className="poll-override-save">Save</button>` and
  `<button className="poll-override-cancel">Cancel</button>`.

Initial selection (R9.3):

| | Interval | Expiry |
|---|---|---|
| New override | `DEFAULT_NEW_INTERVAL_MINUTES` | `DEFAULT_EXPIRY_HOURS` |
| Change, interval is a preset | that preset | `never` when `expires_at` is `null`, else `DEFAULT_EXPIRY_HOURS` |
| Change, interval is not a preset | `custom`, the interval in the input | as above |

**Behaviour**

- Save: each `custom` field goes through `parseWholeNumberInput` with its
  unit and range, interval first; on error show it and do not call the API.
  `never` sends `null`.
- Save: `api.setPollOverride(namespace, name, minutes, hoursOrNull)`; on
  success leave edit mode and call `onChange`. On failure stay in edit mode
  and show the error's message.
- Use default schedule: `api.removePollOverride(namespace, name)`; on success
  call `onChange`; on failure show the message.
- Cancel: leave edit mode, clear any error, call nothing.
- Errors from validation or a request:
  `<div className="poll-override-error" role="alert">{message}</div>`.
- Every button is disabled while a request is running.
- The message of a failed request is `err instanceof Error ? err.message : String(err)`.

### Card (`frontend/src/components/WorkloadCard.tsx`)

New optional prop:

```ts
/** Polling state for this card; without it no polling control is shown. */
polling?: {
  override: PollOverride | null;
  limits: Omit<PollOverrides, 'overrides'>;
  onChange: () => void;
};
```

When `polling` is given, render `<PollOverrideControl …>` with the workload's
`namespace` and `name`, after the `auto-upgrade-policy` badges and before
`scan-exhausted`. Without it the card renders exactly as before.

### Home (`frontend/src/components/Home.tsx`)

- State `pollOverrides: PollOverrides | null`, starting `null`.
- `fetchPollOverrides`: `try { setPollOverrides((await api.getPollOverrides()) ?? null) } catch (err) { console.error(err); setPollOverrides(null) }`.
  It runs once on mount, in its own `useEffect`, and never touches the
  workload list's loading or error state (R9.6).
- Each card gets `polling` only when `pollOverrides` is not `null`: `override`
  is the entry whose `name` and `namespace` both match, or `null`; `limits` is
  `pollOverrides` without `overrides`; `onChange` is `fetchPollOverrides`.
- The existing effects, the scan banner and the calls to `getAllWorkloads` do
  not change.

### Styles (`frontend/public/style.css`)

```css
.poll-override { margin-top: 6px; }
.poll-override button { margin-left: 8px; }
.poll-override select, .poll-override input { margin-left: 8px; }
.poll-override-active {
    display: inline-block;
    color: #0d47a1;
    background-color: #e3f2fd;
    border: 1px solid #2196f3;
    padding: 2px 8px;
    border-radius: 4px;
}
.poll-override-expiry, .poll-override-last, .poll-override-paused, .poll-override-hint {
    margin-left: 8px;
    color: #555;
}
.poll-override-error, .poll-override-last-error { color: #b71c1c; }
```

## R11 Docs

`docs/workload_polling.md`, titled `# Per-workload polling`, with:

- What it is for (a workload under development), and that it adds to
  `system.schedule` without replacing it.
- How to set, change and remove it on the card, with the interval presets and
  the 1–1440 minute range.
- Expiry: 12 hours by default; the presets, custom hours from 1 to 720 and
  "Never"; counted from saving; saving again extends it; an expired override
  is removed within 15 seconds; expiry applies while the switch is off.
- Timing: first poll within 15 seconds of saving; then one interval after the
  previous poll finished; one poll at a time; none during a full scan.
- What a poll does (the Refresh scan, auto-upgrades included) and the
  notification rule of R6.1.
- That `slackwatch.digest: "upgrade"` plus a short override redeploys a
  rebuilt dev tag on the first poll after the push, linking to
  `workload_annotations.md#slackwatchdigest`.
- The API: the three routes, the request and response JSON above, the status
  codes and the error texts, and that it has no login.
- The bullets of "Operational notes" in `requirements.md`, except the last one
  about `CLAUDE.md`.

`docs/SUMMARY.md`: `- [Per-workload Polling](workload_polling.md)` after
Workload Annotations.

`docs/configuration.md`: `poll_overrides_enabled = true` in the `[system]`
example, and a `#### poll_overrides_enabled` section after
`digest_check_enabled` with its default, what `false` does (R7.2), that
overrides still expire while it is `false`, that it is read on every poller
tick, a link to `workload_polling.md`, and the
`SLACKWATCH_SYSTEM.POLL_OVERRIDES_ENABLED` override.

`README.md`: a features bullet, `**Per-workload Polling:** Polls a workload
you are developing more often than the default schedule, set from its card in
the web UI and ending by itself after 12 hours unless you choose otherwise.`

## Tests

| Area | Tests |
|---|---|
| `src/database/client.rs` (task 1) | `poll_overrides_table_is_created_idempotently`, `poll_override_upsert_creates_then_changes_interval_and_expiry`, `poll_override_upsert_clears_last_poll_and_error`, `poll_override_stores_no_expiry_as_null`, `poll_overrides_are_listed_by_namespace_then_name`, `poll_override_delete_reports_whether_it_existed`, `delete_expired_keeps_an_override_saved_again`, `mark_polled_records_time_and_error`, `mark_polled_does_not_recreate_a_removed_override` |
| `src/database/client.rs` (task 2) | `workload_list_keeps_same_name_in_other_namespace`, `workload_list_returns_newest_row_per_workload_in_order`, `last_stored_workload_returns_newest_row`, `last_stored_workload_is_none_when_never_scanned`, `return_workload_returns_newest_row` |
| `src/config.rs` (task 3) | `test_poll_overrides_enabled_defaults_and_overrides` |
| `src/services/poll_override.rs` (task 3) | `k8s_names_are_validated`, `request_accepts_interval_and_expiry_in_range`, `request_defaults_expiry_to_twelve_hours`, `request_accepts_null_as_no_expiry`, `request_rejects_bad_interval`, `request_rejects_bad_expiry`, `request_rejects_non_json`, `expires_at_is_counted_from_now`, `override_without_expiry_never_expires`, `override_expires_at_its_time`, `unparseable_expiry_counts_as_expired`, `expired_overrides_are_listed`, `due_when_never_polled`, `due_one_interval_after_last_poll`, `expired_override_is_not_due`, `nothing_due_while_full_scan_runs`, `due_order_is_most_overdue_first`, `unparseable_last_poll_counts_as_never_polled`, `stored_interval_is_clamped`, `run_due_polls_in_order_and_records_each`, `run_due_records_errors_and_keeps_going`, `run_due_turns_a_panic_into_an_error`, `run_due_stops_when_a_full_scan_starts` |
| `src/services/workloads.rs` (task 4) | `new_update_when_nothing_was_stored`, `new_update_when_previously_not_available`, `new_update_when_latest_version_changed`, `no_new_update_for_same_latest_version`, `no_new_update_when_none_available`, `notice_all_includes_every_update` |
| `src/api.rs` (task 6) | `poll_override_routes_match_paths_and_methods`, `list_poll_overrides_reply_has_switch_limits_and_rows`, `list_poll_overrides_reply_hides_expired_rows`, `put_poll_override_creates_then_changes`, `put_poll_override_sets_default_requested_or_no_expiry`, `put_poll_override_rejects_bad_names_and_bodies`, `put_poll_override_needs_a_scanned_workload`, `put_poll_override_is_refused_when_disabled`, `delete_poll_override_is_idempotent_and_ignores_the_switch` |
| `frontend/src/__tests__/api.test.ts` (task 7) | `getPollOverrides returns the overrides`, `getPollOverrides throws on an unexpected body`, `setPollOverride puts the interval and expiry to the encoded path`, `setPollOverride sends null for no expiry`, `setPollOverride throws the API error text`, `removePollOverride deletes the encoded path` |
| `frontend/src/__tests__/pollInterval.test.ts` (task 7) | `formats intervals in minutes and hours`, `formats expiry hours and days`, `formats a time in UTC`, `returns an unparseable time unchanged`, `accepts a whole number in range`, `rejects empty, fractional, negative and out-of-range input with the unit` |
| `frontend/src/__tests__/PollOverrideControl.test.tsx` (task 8) | `shows the default schedule and a button to poll more often`, `offers no button when polling is disabled`, `shows the interval, expiry, last poll and last error of an override`, `shows No expiry for an override without one`, `marks an override paused when polling is disabled`, `starts a new override on 5 min and 12 h`, `saves a preset interval and expiry and calls onChange`, `saves no expiry when Never is chosen`, `saves a custom interval and a custom expiry`, `rejects an invalid custom value without calling the API`, `shows the API error when saving fails`, `opens the editor on the current interval and Never when it has no expiry`, `cancel leaves edit mode without saving`, `removes the override and calls onChange` |
| `frontend/src/__tests__/WorkloadCard.test.tsx` (task 8) | `renders the polling control only when polling is given` |
| `frontend/src/__tests__/Home.test.tsx` (task 8) | `passes each card its polling override`, `renders cards without polling controls when overrides fail to load` |

Notes for the tests:

- Database tests use `Connection::open_in_memory()` and `create_tables`, never
  `data.db`, and give each workload its own name.
- Time is passed in as a string or a `DateTime` built from a fixed RFC 3339
  value; no test reads the clock to decide a result.
- The `run_due` tests pass fake `poll` closures that return a value, an error
  or `panic!`, and collect `record` calls into a `Vec`. `should_stop` reads an
  `Arc<AtomicBool>` or a counter. No test sleeps.
- The API tests use namespace `ns-a` and name `app-b`, so a swapped argument
  fails. They build the database with `create_tables` and
  `insert_workload_with`, and pass a fixed `now`.
- `test_poll_overrides_enabled_defaults_and_overrides` follows
  `test_digest_check_enabled_defaults_and_overrides`, with `TEST_MUTEX` and
  `clear_env`.
- Frontend tests use `@testing-library/react` (`render`, `fireEvent`,
  `waitFor`) and `vi.mock('../api', …)`. `@testing-library/user-event` is not
  installed; do not add it. New test files start with the
  `// @vitest-environment jsdom` pragma and the jest-dom import, as
  `Home.test.tsx` does.
- `api.test.ts` adds `put` and `delete` to its axios mock and resets them in
  `beforeEach`. `Home.test.tsx` adds `getPollOverrides` to its api mock.
  Existing assertions do not change.
