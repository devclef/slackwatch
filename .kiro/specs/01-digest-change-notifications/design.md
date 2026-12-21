# Design: 01 Digest change notifications

## Overview

One scan of one workload gains a second step after the tag comparison:

    discover pod ─▶ tag scan (unchanged) ─▶ digest check ─▶ store ─▶ notify
                                            │
                                            ├─ look up the registry digest of image:tag
                                            ├─ read the latest observation from SQLite
                                            ├─ evaluate (pure function)
                                            └─ store a baseline or a change

The digest check reads two things the pod gives us (its running digest and its
`slackwatch.digest` annotation) and one thing the registry gives us (the
digest behind the tag). It writes four fields on the `Workload` and, at most,
one row in a new `digest_observations` table. It returns a `DigestChange` when
there is something to notify.

Where each piece lives:

| Piece | File |
|---|---|
| Types: `DigestStatus`, `DigestObservation`, `RunningState`, `DigestChange`, new `Workload` fields | `src/models/mod.rs` |
| Columns on `workloads`, table `digest_observations` and its functions | `src/database/client.rs` |
| `get_digest_for_image` | `src/repocheck/mod.rs` |
| `image_tag`, `running_digest_of`, the annotation | `src/kubernetes/client.rs` |
| `DigestPolicy`, `evaluate_digest`, `check_digest` | `src/services/digest.rs` (new) |
| `system.digest_check_enabled` | `src/config.rs` |
| `build_digest_payloads`, `send_digest_notification` | `src/notifications/ntfy.rs` |
| Calling the check and the notification | `src/services/workloads.rs` |
| Card and types | `frontend/src/components/WorkloadCard.tsx`, `frontend/src/types.ts`, `frontend/public/style.css` |

No new crate is needed. `oci-distribution` 0.11 already has
`Client::fetch_manifest_digest`, and `k8s-openapi` already exposes
`ContainerStatus::image_id`.

## Types

All in `src/models/mod.rs`.

```rust
/// Outcome of the digest check for one workload in one scan.
#[derive(
    strum_macros::Display, strum_macros::EnumString, Debug, Serialize, Deserialize,
    Clone, Copy, PartialEq, Eq, Default,
)]
pub enum DigestStatus {
    /// No registry digest was looked up in this scan.
    #[default]
    Unknown,
    Unchanged,
    /// The tag was re-pushed and the pod has not picked the new image up.
    Changed,
}

/// One row of `digest_observations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestObservation {
    pub digest: String,
    /// `None` for a baseline, the digest it replaced for a change.
    pub previous_digest: Option<String>,
    /// What the pod ran when this was observed.
    pub running_digest: Option<String>,
    pub observed_at: String,
}

/// What the pods ran when a change was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningState {
    OnNewBuild,
    OnOldBuild,
    Unknown,
}

/// A change to notify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestChange {
    pub name: String,
    pub namespace: String,
    pub image: String,
    pub previous: String,
    pub current: String,
    pub running: RunningState,
}
```

New fields on `Workload`, every one with `#[serde(default)]`, added after
`auto_upgrade`:

| Field | Type | Meaning |
|---|---|---|
| `running_digest` | `Option<String>` | From the pod (R2.1). |
| `registry_digest` | `Option<String>` | From the registry, set by the digest check. |
| `digest_status` | `DigestStatus` | Set by the digest check; `Unknown` otherwise. |
| `digest_changed_at` | `Option<String>` | RFC 3339 time of the change observation (R4.7). |
| `digest_policy` | `Option<String>` | The raw `slackwatch.digest` annotation. Not stored in SQLite. |

Every place that builds a `Workload` from another `Workload` must carry these
fields over: `result_or_error` and `evaluate_tags` in
`src/services/workloads.rs`. Use struct update syntax (`..workload.clone()`) or
copy each field. `create_workload_from_pod` sets `running_digest` and
`digest_policy` (see "R2") and leaves the other three at `None` / `Unknown`.
Test fixtures in `src/database/client.rs`, `src/gitops/mod.rs` and
`src/notifications/ntfy.rs` get the new fields with `None` / `Unknown`.

`short_digest` also lives in `src/models/mod.rs`:

```rust
/// The first 12 hex characters of a digest, without the `sha256:` prefix.
/// A shorter or prefix-less value is returned as it is, never panicking.
pub fn short_digest(digest: &str) -> &str
```

It strips one leading `sha256:` if present, then returns at most the first 12
bytes of the rest, cutting only on a character boundary.

## R1 Look up the registry digest of a tag

In `src/repocheck/mod.rs`:

```rust
/// The digest the registry serves for `image`'s tag, or `None` when the
/// image has no tag to look up.
pub async fn get_digest_for_image(image: &str) -> Result<Option<String>, String>
```

Steps:

1. `Reference::try_from(image)`; a parse error becomes `Err(e.to_string())`.
2. If `reference.tag()` is `None`, return `Ok(None)` (R1.2: digest-only
   reference).
3. Build a tag-only reference, so a pinned digest is not what gets asked for:
   `Reference::with_tag(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned())`.
4. Call `client.fetch_manifest_digest(&tag_reference, &RegistryAuth::Anonymous)`
   through `digest_with_retries` (below), with a fresh
   `Client::new(ClientConfig::default())` as `get_tags_for_image` does.
5. Map an error with the existing `describe_fetch_error(image, &e)`.
6. Trim the result. An empty string is `Err("registry returned no digest for <image>")`.
   Otherwise `Ok(Some(digest))`.

`fetch_manifest_digest` sends a `HEAD` for the manifest and reads the
`Docker-Content-Digest` header. It accepts image-index media types, so a
multi-arch tag gives the index digest.

### Pacing and retries

```rust
type DigestFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, OciDistributionError>> + Send + 'a>>;

/// Run one digest request under the shared per-registry pace.
async fn digest_with_retries<F>(registry: &str, what: &str, mut fetch: F)
    -> Result<String, OciDistributionError>
where
    F: FnMut() -> DigestFuture<'static>,
```

It is a small loop of its own, modelled on `fetch_tags_page`, that reuses the
existing helpers and constants. Do not change `fetch_tags_page` or
`collect_tag_pages`.

- Before each attempt, sleep for `with_pace(registry, |p| p.0)` when it is not
  zero.
- Wrap the attempt in `tokio::time::timeout(REQUEST_TIMEOUT, fetch())`.
- Success: `with_pace(registry, Pace::on_success)`, return the digest.
- `is_rate_limited(&e)`: count it. Give up and return `e` when the count is
  over `MAX_RATE_LIMIT_RETRIES` or `retry_after_hint(&e)` is above `MAX_PACE`.
  Otherwise `with_pace(registry, |p| p.on_rate_limited(hint))` and try again.
- Any other error: return it at once.
- Timeout: count it. Over `MAX_TIMEOUT_RETRIES` return
  `OciDistributionError::GenericError(Some(format!("timed out after {REQUEST_TIMEOUT:?} fetching the digest of {what}")))`.
  Otherwise sleep `FIRST_TIMEOUT_DELAY * 2^(n-1)` and try again.

`what` is the image string, used only in log lines.

## R2 Read what the pod runs

In `src/kubernetes/client.rs`, three small functions that take values and
return values, so tests need no cluster:

```rust
/// The tag of an image reference; `latest` when it has none.
fn image_tag(image: &str) -> String

/// The `sha256:<hex>` the named container of `pod` runs, when the runtime
/// reports a repository digest.
fn running_digest_of(pod: &Pod, container: &str) -> Option<String>

/// The `sha256:<hex>` after `@` in an `imageID`.
fn digest_in_image_id(image_id: &str) -> Option<String>
```

`image_tag`:

- `Reference::try_from(image)` succeeded: `reference.tag()` or `"latest"`.
  (`oci_distribution::Reference` is already a dependency; add the `use`.)
- It failed: fall back to today's behaviour,
  `image.split(':').nth(1).unwrap_or("latest")`.

| Image | Tag |
|---|---|
| `nginx:1.25.3` | `1.25.3` |
| `ghcr.io/org/app:v2.0.0` | `v2.0.0` |
| `registry.local:5000/app:1.2.3` | `1.2.3` |
| `ghcr.io/org/app:1.2.3@sha256:<64 hex>` | `1.2.3` |
| `ghcr.io/org/app@sha256:<64 hex>` | `latest` |
| `nginx` | `latest` |

`digest_in_image_id` finds the last `@sha256:` in the string and returns
`sha256:` plus the characters after it, only when those are exactly 64 ASCII
hex digits. Everything else is `None`.

| `imageID` | Result |
|---|---|
| `ghcr.io/org/app@sha256:<64 hex>` | `Some("sha256:<64 hex>")` |
| `docker-pullable://nginx@sha256:<64 hex>` | `Some("sha256:<64 hex>")` |
| `docker://sha256:<64 hex>` (a local image id, not a repository digest) | `None` |
| `sha256:<64 hex>` | `None` |
| `` (empty) | `None` |
| `repo@sha256:abc` | `None` |

`running_digest_of` looks in `pod.status.container_statuses` for the entry
whose `name` equals `container` and passes its `image_id` to
`digest_in_image_id`.

`create_workload_from_pod` then sets:

- `current_version: image_tag(&image)`,
- `running_digest: running_digest_of(&pod, &name)`,
- `digest_policy: annotations.get("slackwatch.digest").cloned()`.

## R3 Switches

### The setting

In `src/config.rs`, on `System`, next to `auto_upgrade_enabled`:

```rust
/// Global switch for the digest check (`slackwatch.digest`).
#[serde(default = "default_digest_check_enabled")]
pub digest_check_enabled: bool,
```

`default_digest_check_enabled()` returns `true`, and `System::default()` sets
the field from it.

### The annotation

In `src/services/digest.rs` (new; add `pub mod digest;` to
`src/services/mod.rs`), mirroring `AutoUpgradePolicy`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestPolicy { Notify, Off }

impl FromStr for DigestPolicy { type Err = String; … }

impl DigestPolicy {
    /// No annotation means `Notify`.
    pub fn from_annotation(value: Option<&str>) -> Result<Self, String>
}
```

Parsing trims and lower-cases the value:

| Value | Policy |
|---|---|
| absent, `""`, `notify`, `on`, `true` | `Notify` |
| `off`, `none`, `false`, `disabled` | `Off` |
| anything else | `Err("Invalid slackwatch.digest value '<value>': expected notify or off")` |

## R4 Detect a change

### Storage

In `create_tables` in `src/database/client.rs`.

Columns on `workloads`, added with the existing `add_column_if_missing` after
the `auto_upgrade` line, in this order, so `SELECT *` positions of the older
columns do not move:

    running_digest TEXT, registry_digest TEXT, digest_status TEXT, digest_changed_at TEXT

`insert_workload` writes them: the two digests and `digest_changed_at` as the
value or `""`, `digest_status` as `to_string()`. `return_workload` and
`return_all_workloads` read them **by column name**, the way
`read_auto_upgrade` does: an empty or `NULL` text is `None`; a `digest_status`
that is `NULL`, empty or not a known name is `DigestStatus::Unknown`. Both
readers set `digest_policy: None`.

The new table:

```sql
CREATE TABLE IF NOT EXISTS digest_observations (
    id              INTEGER PRIMARY KEY,
    name            TEXT NOT NULL,
    namespace       TEXT NOT NULL,
    image           TEXT NOT NULL,
    digest          TEXT NOT NULL,
    previous_digest TEXT,
    running_digest  TEXT,
    observed_at     TEXT NOT NULL
)
```

Its functions, each with a `_with(conn, …)` twin that tests call on
`Connection::open_in_memory()`, as `record_auto_upgrade` has:

```rust
/// The newest observation (highest id) for this workload and image string.
pub fn latest_digest_observation(name: &str, namespace: &str, image: &str)
    -> Result<Option<DigestObservation>>

pub fn record_digest_observation(name: &str, namespace: &str, image: &str,
    observation: &DigestObservation) -> Result<()>
```

All values are bound parameters (`rusqlite::params!`), never formatted into
the SQL text. `previous_digest` and `running_digest` are stored as `NULL` when
`None`.

### Evaluating

In `src/services/digest.rs`, a pure function:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestRecord {
    Baseline,
    Change { previous: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestEvaluation {
    pub status: DigestStatus,
    pub changed_at: Option<String>,
    /// What the caller must store, if anything.
    pub record: Option<DigestRecord>,
}

pub fn evaluate_digest(
    current: Option<&str>,          // registry digest now
    running: Option<&str>,          // running digest now
    last: Option<&DigestObservation>,
    now: &str,                      // RFC 3339, used for a new change
) -> DigestEvaluation
```

"Picked up" for an observation `o` and the values now:

    running == Some(current)
    || (running.is_some() && o.running_digest.is_some() && running != o.running_digest.as_deref())

The cases, checked in this order:

| # | `current` | `last` | `status` | `changed_at` | `record` |
|---|---|---|---|---|---|
| A | `None` | any | `Unknown` | `None` | `None` |
| B | `Some(c)` | `None` | `Unchanged` | `None` | `Baseline` |
| C | `Some(c)` | `digest != c` | `Unchanged` if `running == Some(c)`, else `Changed` | `Some(now)` | `Change { previous: last.digest }` |
| D | `Some(c)` | `digest == c`, `previous_digest` is `None` | `Unchanged` | `None` | `None` |
| E | `Some(c)` | `digest == c`, `previous_digest` is `Some`, picked up | `Unchanged` | `Some(last.observed_at)` | `None` |
| F | `Some(c)` | `digest == c`, `previous_digest` is `Some`, not picked up | `Changed` | `Some(last.observed_at)` | `None` |

A tag that moves `A → B → A` is two changes: case C applies each time, because
only the latest observation is compared.

### Running the check

In `src/services/digest.rs`:

```rust
/// Registry digests looked up during one scan, keyed by image string, so an
/// image shared by several workloads is looked up once.
pub type DigestCache = HashMap<String, Result<Option<String>, String>>;

/// Run the digest check for one scanned workload. Fills its digest fields
/// and returns the change to notify, if this scan found a new one.
pub async fn check_digest(
    workload: &mut Workload,
    enabled: bool,
    cache: &mut DigestCache,
) -> Option<DigestChange>
```

Steps. Every early return leaves `registry_digest` `None`, `digest_status`
`Unknown` and `digest_changed_at` `None`:

1. `enabled` is `false`: return `None` (R3.1).
2. `DigestPolicy::from_annotation(workload.digest_policy.as_deref())`:
   - `Err(e)`: `log::warn!`, set `workload.error = Some(e)` only when
     `workload.error` is `None`, return `None` (R3.3).
   - `Ok(Off)`: return `None` (R3.2).
3. Look the digest up: use `cache` when it has `workload.image`, otherwise call
   `get_digest_for_image(&workload.image)` and insert the result.
   - `Err(e)`: `log::warn!` with the workload name, return `None` (R4.5). Do
     not touch `workload.error`.
   - `Ok(None)`: return `None`.
4. `latest_digest_observation(&workload.name, &workload.namespace, &workload.image)`.
   Call it directly, as `apply_auto_upgrade` calls
   `auto_upgrade_already_applied`. A database error: `log::warn!`, return
   `None`.
5. `evaluate_digest(Some(&current), workload.running_digest.as_deref(), last.as_ref(), &now)`
   with `now = chrono::Utc::now().to_rfc3339()`.
6. Set `workload.registry_digest = Some(current)`, `digest_status` and
   `digest_changed_at` from the evaluation.
7. Store what `record` says with `record_digest_observation`, using
   `DigestObservation { digest: current, previous_digest, running_digest: workload.running_digest.clone(), observed_at: now }`.
   A database error is logged; the function still returns what step 8 says.
8. For `Change { previous }` return
   `Some(DigestChange { name, namespace, image, previous, current, running })`,
   where `running` is `OnNewBuild` when the running digest equals `current`,
   `OnOldBuild` when it equals `previous`, and `Unknown` otherwise. For every
   other record return `None`.

Two pods of one workload give two `Workload`s with the same name, namespace
and image in one scan. The first stores the change; the second finds it as the
latest observation (case E or F), so the change is returned once.

### Calling it from the scan

In `src/services/workloads.rs`:

- `digest_check_enabled()`: `Settings::new()` gives
  `settings.system.digest_check_enabled`; on a settings error `log::warn!` and
  use `true`, the way `load_registry_max_pages` in `src/api.rs` falls back.
- `fetch_and_update_all_watched`: read the switch once and create one
  `DigestCache` before the loop. For each workload, after `result_or_error`
  and before `store_scan`, call
  `check_digest(&mut result.workload, enabled, &mut digest_cache).await` and
  collect the `Some` values.
- `update_single_workload`: the same, with a cache of its own.
- `finish_scan` takes the changes as a second argument,
  `finish_scan(results: Vec<ScanResult>, digest_changes: Vec<DigestChange>)`.
  After the existing update notification it calls
  `send_digest_notification(&digest_changes)` when the list is not empty and
  logs an error, as it does for `send_batch_notification`.

`check_digest` runs for a workload whose tag scan failed too: its result still
carries the image, the running digest and the annotation. It never changes
`update_available`, `latest_version` or `auto_upgrade_target` (R4.8).

## R5 Notify

In `src/notifications/ntfy.rs`:

```rust
/// Changes listed in one digest message. No action buttons are attached, so
/// the limit is the message size, not `NTFY_MAX_ACTIONS`.
const DIGEST_CHANGES_PER_MESSAGE: usize = 10;

fn build_digest_payloads(changes: &[DigestChange], topic: &str) -> Vec<Payload>

pub async fn send_digest_notification(changes: &[DigestChange]) -> Result<(), NtfyError>
```

`build_digest_payloads` makes one payload per chunk of
`DIGEST_CHANGES_PER_MESSAGE`:

- Title: `SlackWatch: image rebuilt`, or `SlackWatch: image rebuilt (i/n)`
  when there is more than one chunk.
- Message, Markdown:

      **Image changed under the same tag**

      - **<name>** (`<image>`): `<short previous>` → `<short current>` — pods still run the old build
      - **<name>** (`<image>`): `<short previous>` → `<short current>` — pods already run the new build
      - **<name>** (`<image>`): `<short previous>` → `<short current>`

      A restart pulls the new build only with `imagePullPolicy: Always` or on a node without a cached copy.

  The suffix after `—` is chosen by `RunningState`: `OnOldBuild`,
  `OnNewBuild`, and none for `Unknown`. Digests go through `short_digest`.
- `.tags(["Digest"])`, `.priority(Priority::Low)`, `.markdown(true)`, no
  actions.

`send_digest_notification` mirrors `send_batch_notification`: an empty list
returns `Ok(())` and sends nothing; `load_settings()` failing logs and returns
`Ok(())`; each payload is sent with the blocking dispatcher and a failure is
logged, not returned.

## R6 Show it

### API

Nothing to add in `src/api.rs`: `GET /api/workloads` serialises `Workload`,
and the new fields have `#[serde(default)]`, so the request bodies of
`/api/workloads/update` and `/api/workloads/upgrade` still deserialise without
them. `digest_status` serialises as `"Unknown"`, `"Unchanged"` or `"Changed"`.

### Frontend

`frontend/src/types.ts`, on `Workload`, all optional:

```ts
registry_digest?: string | null;
running_digest?: string | null;
digest_status?: 'Unknown' | 'Unchanged' | 'Changed';
digest_changed_at?: string | null;
```

`frontend/src/components/WorkloadCard.tsx`:

- A helper `shortDigest(digest: string): string` in the same file: remove one
  leading `sha256:`, return the first 12 characters.
- After the "Last Scanned" line, when `registry_digest` is set:
  `<div className="workload-digest" title={workload.registry_digest}>Digest: {shortDigest(workload.registry_digest)}</div>`.
- After the auto-upgrade badge, when `digest_status === 'Changed'`:
  `<div className="digest-changed">Rebuilt upstream</div>`, and when
  `digest_changed_at` is set the text is
  `Rebuilt upstream · detected <YYYY-MM-DD>`, the date being the first 10
  characters of `digest_changed_at`.
- Nothing else on the card changes.

`frontend/public/style.css`: a `.digest-changed` rule, an inline-block badge
shaped like `.auto-upgrade-policy` with the amber colours of `.regex-error`
(`color: #cc6600; background-color: #fff3e0; border: 1px solid #ff9800`), and
a `.workload-digest` rule with `font-family: monospace`.

## R7 Document it

- `docs/workload_annotations.md`: a `### slackwatch.digest` section under
  "Main annotations": what the check does, the value table from "The
  annotation", that the first scan only records a baseline, what the
  notification's three line endings mean, the `imagePullPolicy` note, and that
  private images are not supported.
- `docs/configuration.md`: `digest_check_enabled = true` in the `[system]`
  example and a `#### digest_check_enabled` section after
  `auto_upgrade_enabled`, in the same shape (default, description, the
  `SLACKWATCH_SYSTEM.DIGEST_CHECK_ENABLED` override).
- `README.md`: one feature bullet.

## Tests

Backend tests are `#[cfg(test)]` modules in the file they test, built from
values in the test. None reaches a registry, a cluster, ntfy or a Git remote.

| Area | Tests |
|---|---|
| `src/models/mod.rs` | `workload_without_digest_fields_still_deserializes`, `digest_status_round_trips_as_text`, `short_digest_cuts_to_twelve_hex`, `short_digest_keeps_short_or_unprefixed_values` |
| `src/database/client.rs` | `migrates_schema_and_reads_digest_columns`, `digest_columns_round_trip_through_insert`, `latest_digest_observation_is_none_when_empty`, `latest_digest_observation_returns_newest_for_same_image`, `digest_observations_are_kept_apart_by_workload_and_image` |
| `src/repocheck/mod.rs` | `digest_lookup_returns_digest_on_success`, `digest_lookup_retries_once_after_rate_limit`, `digest_lookup_returns_other_errors_at_once`, `digest_lookup_gives_up_on_long_retry_after`, `digest_only_reference_has_no_tag_to_look_up` |
| `src/kubernetes/client.rs` | `image_tag_handles_ports_digests_and_missing_tags`, `digest_in_image_id_accepts_only_repo_digests`, `running_digest_of_matches_container_by_name`, `running_digest_of_is_none_without_status` |
| `src/config.rs` | `test_digest_check_enabled_defaults_and_overrides` |
| `src/services/digest.rs` | `policy_parses_known_values`, `policy_rejects_unknown_value`, one test per case of `evaluate_digest` (`evaluate_case_a_no_registry_digest`, `evaluate_case_b_first_digest_is_baseline`, `evaluate_case_c_new_digest_is_change`, `evaluate_case_d_baseline_unchanged`, `evaluate_case_e_change_picked_up`, `evaluate_case_f_change_not_picked_up`), `evaluate_change_already_running_new_build_is_unchanged`, `check_is_skipped_when_disabled`, `check_is_skipped_when_policy_is_off`, `check_reports_invalid_policy_in_empty_error`, `check_keeps_existing_error_on_invalid_policy` |
| `src/notifications/ntfy.rs` | `digest_payload_lists_each_change_with_short_digests`, `digest_payload_running_state_suffixes`, `digest_payloads_chunk_at_ten`, `digest_payload_has_low_priority_and_no_actions` |
| `frontend/src/__tests__/WorkloadCard.test.tsx` (new) | `shows the short registry digest with the full digest as title`, `shows the rebuilt badge with the detection date when Changed`, `shows the rebuilt badge without a date when digest_changed_at is missing`, `shows no badge when Unchanged`, `renders without digest fields` |

Notes for the tests:

- `PACES` in `src/repocheck/mod.rs` is global. Each test that goes through
  `digest_with_retries` uses a registry name of its own
  (`digest-test-1.invalid`, …), so tests pass in any order.
- The rate-limit tests build errors the way the existing tests in that file
  do. Keep real sleeping short: one 429 costs `MIN_PACE` (250 ms). Do not test
  the timeout path or the give-up-after-seven path; both need many seconds.
- The four `check_*` tests cover only the paths of `check_digest` that return
  before any registry or database call (steps 1 and 2).
- Database tests call the `_with(conn, …)` functions on
  `Connection::open_in_memory()` after `create_tables(&conn)`.
- A `Pod` for the Kubernetes tests is built from `k8s_openapi` types with
  `..Default::default()`.
