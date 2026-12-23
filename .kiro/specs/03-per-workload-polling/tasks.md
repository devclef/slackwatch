# Tasks: 03 Per-workload polling

## Rules for every task

- An override adds scans of one workload. No task changes `system.schedule`,
  `run_scheduler`, which workloads a full scan covers, or how a scan fetches,
  filters or compares tags.
- Full scans, the Refresh button and the ntfy re-scan keep notifying,
  auto-upgrading and storing exactly as today. Only an override poll uses
  `UpdateNotice::NewSince`.
- A failure in new code never fails a full scan, never stops the poller and
  never panics: it is logged, and for an override poll stored as its
  `last_error`.
- New Rust functions take `name` before `namespace`. Only the URL is
  `/api/poll-overrides/{namespace}/{name}`. Tests use different values for the
  two.
- Times are written with `chrono::Utc` and `to_rfc3339()`, and compared in
  Rust after parsing, never as strings in SQL.
- Names, namespaces, intervals, expiries and request bodies come from HTTP.
  Validate them as `design.md` says before use. SQL uses bound parameters
  only; never format a value into SQL text.
- Do not add `PUT` or `DELETE` to the CORS settings in `src/api.rs`.
- Tests never reach a real cluster, registry, ntfy server or Git remote, and
  never open `data.db`. Database tests use `Connection::open_in_memory()` and
  the `_with(conn, …)` functions. No test reads the clock to decide a result,
  and none sleeps.
- No new crate and no new npm package. No new `#[allow(...)]`. Code passes
  `cargo clippy --locked --all-targets -- -D warnings`.
- Existing tests keep passing with their assertions unchanged. Adding entries
  to an existing mock (`api.test.ts`, `Home.test.tsx`) is allowed.
- Use the names, signatures, texts, CSS classes and test names in `design.md`
  exactly; later tasks and the frontend rely on them.
- Do not touch `.kiro/**`, `.github/**`, `scripts/check.sh`, `CLAUDE.md` or
  `k8s/**`. No task needs them: `CLAUDE.md` was updated with the spec.
- Stay under `max_changed_lines` (1500) in `.github/agents.json`; one concern
  per task.

- [x] 1. Store polling overrides in SQLite
  - Agent: `backend-dev` · Depends on: none
  - Scope: `src/models/mod.rs`, `src/database/client.rs`
  - Design: "Types"; "R1–R4 Storage"; "Tests" (row `src/database/client.rs` (task 1))
  - Acceptance:
    - `PollOverride` exists in `src/models/mod.rs` with the fields, doc comments and derives in the design, and serialises to the JSON shown there.
    - `create_tables` creates `poll_overrides` with the columns and primary key in the design, and stays idempotent. `create_tables` and `insert_workload_with` are `pub(crate)`; their behaviour does not change.
    - `list_poll_overrides`, `upsert_poll_override_with`, `delete_poll_override_with`, `delete_expired_poll_override` and `mark_poll_override_polled` (with their twins) exist with the signatures and SQL in the design, and bind every value.
    - An upsert keeps `created_at`, sets `updated_at` and `expires_at`, stores no expiry as `NULL`, and clears `last_polled_at` and `last_error`.
    - `delete_expired_poll_override` deletes only when the stored `expires_at` equals the one given, so an override saved again is kept.
    - `mark_poll_override_polled` on a removed override changes nothing and creates no row.
    - A stored `interval_minutes` that does not fit `u32` is an error, not a panic.
    - The nine tests listed for task 1 are added.
  - _Requirements: R1.2, R2.1, R2.2, R3.2, R3.3, R4.3, R4.7, R5.4_

- [x] 2. Read the newest stored scan of a workload, in the list and alone
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/database/client.rs`
  - Design: "R10 Stored workloads"; "Tests" (row `src/database/client.rs` (task 2))
  - Acceptance:
    - `return_all_workloads_with` uses the query in the design: the newest row (highest `id`) of each name and namespace, ordered by namespace, then name.
    - After a full scan of `ns-a/app` and `ns-b/app` and a later single scan of `ns-a/app`, the list has both, and `ns-a/app` is the newer row.
    - `last_stored_workload` and `last_stored_workload_with` return the newest row of the workload, or `None` when it was never scanned.
    - `return_workload_with` returns the newest row through `last_stored_workload_with`, keeps its signature, and still fails with `QueryReturnedNoRows` for an unknown workload. `return_workload` and its caller in `src/api.rs` are otherwise unchanged.
    - The five tests listed for task 2 are added, and the existing tests in the file pass unchanged.
  - _Requirements: R10.1, R10.2, R6.1, R1.3_

- [x] 3. Add the switch, the limits, validation, expiry and the due-poll logic
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/config.rs`, `src/services/poll_override.rs` (new), `src/services/mod.rs`
  - Design: "R7 The switch"; "R4–R5 Polling logic" > "Limits", "Validation", "Expiry", "Global switch, read with a fallback", "Which overrides are due", "Running the due polls"; "Tests" (rows `src/config.rs` and `src/services/poll_override.rs`)
  - Acceptance:
    - `System::poll_overrides_enabled` exists, is `true` when absent and in `System::default()`, and can be set to `false` from a config file.
    - The six constants have the values in the design.
    - `valid_k8s_name` and `parse_override_request` give the results in the design, in its order and with its exact error texts. An absent `expires_in_hours` gives `Some(12)`; `null` gives `None`.
    - `expires_at_for`, `is_expired` and `expired_overrides` are pure and follow the design, including "an unparseable expiry is expired" and "the boundary is expired".
    - `poll_overrides_enabled` falls back to `true` with a warning when settings cannot be loaded.
    - `due_overrides` is pure and follows steps 1 to 6 of the design, including leaving out expired overrides, the clamp and the order.
    - `run_due` runs polls one at a time in their own tasks, turns a panic into `poll panicked`, stops before the next poll when `should_stop` is true, and calls `record` once for each poll that ran.
    - `poll_tick` and `run_poll_overrides` are not added yet. Nothing calls `run_due` yet.
    - The test listed for `src/config.rs` and the twenty-three listed for `src/services/poll_override.rs` are added.
  - _Requirements: R1.1, R4.1, R4.2, R4.3, R4.4, R5.2, R5.3, R5.4, R7.1, R7.3, R8.2, R8.4_

- [x] 4. Scan one workload for an override poll without repeating notifications
  - Agent: `backend-dev` · Depends on: 2
  - Scope: `src/services/workloads.rs`
  - Design: "R5–R6 The single-workload scan"; "Tests" (row `src/services/workloads.rs`)
  - Acceptance:
    - `UpdateNotice`, `UpdateNotice::includes`, `is_new_update`, `scan_found_workload` and `poll_single_workload` exist as in the design, and `is_new_update` gives the results of its table.
    - `update_single_workload` keeps its signature and behaviour and uses `UpdateNotice::All`.
    - `fetch_and_update_all_watched` passes `&UpdateNotice::All` to `finish_scan`.
    - The only change inside `finish_scan` is the added `notice.includes(&workload)` in the update test. Auto-upgrades and the digest notification are untouched.
    - `poll_single_workload` reads the stored scan before it scans, and returns the error texts in the design.
    - The six tests listed for `src/services/workloads.rs` are added.
  - _Requirements: R1.4, R5.1, R5.5, R6.1, R6.2, R6.3_

- [x] 5. Run the poller beside the scheduler
  - Agent: `backend-dev` · Depends on: 3, 4
  - Scope: `src/services/poll_override.rs`, `src/main.rs`
  - Design: "R4–R5 Polling logic" > "The loop (task 5)"
  - Acceptance:
    - `poll_tick` follows steps 1 to 6 of the design: it reads the overrides, removes the expired ones through `delete_expired_poll_override` with the `expires_at` it read and logs each removal, returns when the switch is off, skips polling while a full scan runs, polls the due ones through `run_due` and `poll_single_workload`, and stores each finish time and error with `mark_poll_override_polled`.
    - Expired overrides are removed whether the switch is on or off.
    - The finish time is taken after the poll, not before.
    - `run_poll_overrides` logs `Polling override loop started` and calls `poll_tick` every `POLL_TICK`, forever.
    - `main` spawns `run_poll_overrides` after the scheduler, with the comment in the design. Nothing else in `main.rs` changes.
    - No call in `poll_tick` can panic the loop: database and settings errors are logged.
    - Existing tests pass. This task adds no test; its decisions are tested in task 3.
  - _Requirements: R1.5, R2.2, R3.1, R4.4, R4.6, R4.7, R5.1, R5.2, R5.3, R5.4, R5.6, R7.2, R7.3_

- [x] 6. Add the polling override API
  - Agent: `backend-dev` · Depends on: 2, 3
  - Scope: `src/api.rs`
  - Design: "R8 API"; "Tests" (row `src/api.rs`)
  - Acceptance:
    - `GET /api/poll-overrides`, `PUT /api/poll-overrides/{namespace}/{name}` and `DELETE /api/poll-overrides/{namespace}/{name}` are routed through `poll_overrides_list_path` and `poll_override_item_path`, and added to `routes` before `static_files`.
    - `list_poll_overrides_reply`, `put_poll_override_reply` and `delete_poll_override_reply` follow the checks, order, status codes, JSON and error texts in the design.
    - GET returns the switch, the six limit fields and only the overrides that have not expired at `now`.
    - PUT stores `expires_at_for(now, hours)`: 12 hours without the field, the given hours, or no expiry for `null`.
    - The PUT body is limited to 1024 bytes and read as bytes, so invalid JSON gets the 400 `{error}` reply, not a warp rejection.
    - A PUT for a workload never stored is 404; with the switch off it is 409 and stores nothing; DELETE is 204 whether or not an override existed, and also works with the switch off.
    - The `cors()` settings are unchanged.
    - The nine tests listed for `src/api.rs` are added, using namespace `ns-a`, name `app-b` and a fixed `now`.
  - _Requirements: R1.3, R2.1, R3.2, R4.1, R4.3, R4.5, R7.2, R8.1, R8.2, R8.3, R8.4, R8.5, R8.6_

- [x] 7. Add the frontend types, API calls and interval and expiry helpers
  - Agent: `frontend-dev` · Depends on: none
  - Scope: `frontend/src/types.ts`, `frontend/src/api.ts`, `frontend/src/pollInterval.ts` (new), `frontend/src/__tests__/api.test.ts`, `frontend/src/__tests__/pollInterval.test.ts` (new)
  - Design: "R9 Frontend" > "Types", "API client", "Helpers"; "Tests" (rows `api.test.ts` and `pollInterval.test.ts`)
  - Acceptance:
    - `PollOverride` and `PollOverrides` exist in `frontend/src/types.ts` as in the design.
    - `api.getPollOverrides`, `api.setPollOverride` and `api.removePollOverride` call the URLs and methods in the design, encode the namespace and the name, always send `expires_in_hours` (as `null` for no expiry), and throw the API's `{error}` text on failure.
    - `formatInterval`, `formatHours`, `formatUtc` and `parseWholeNumberInput` give the results in the design; `formatUtc` converts any offset to UTC.
    - The existing API functions and their tests are unchanged, apart from `put` and `delete` added to the axios mock.
    - The six tests listed for `api.test.ts` and the six for `pollInterval.test.ts` are added.
  - _Requirements: R1.1, R4.2, R8.1, R8.2, R8.3, R9.1, R9.4_

- [ ] 8. Set, change and remove an override from the workload card
  - Agent: `frontend-dev` · Depends on: 7
  - Scope: `frontend/src/components/PollOverrideControl.tsx` (new), `frontend/src/components/WorkloadCard.tsx`, `frontend/src/components/Home.tsx`, `frontend/public/style.css`, `frontend/src/__tests__/PollOverrideControl.test.tsx` (new), `frontend/src/__tests__/WorkloadCard.test.tsx`, `frontend/src/__tests__/Home.test.tsx`
  - Design: "R9 Frontend" > "The control", "Card", "Home", "Styles"; "Tests" (rows `PollOverrideControl.test.tsx`, `WorkloadCard.test.tsx`, `Home.test.tsx`)
  - Acceptance:
    - `PollOverrideControl` renders the view and edit states with the exact texts, classes and ARIA labels in the design, starts on the selections in its "Initial selection" table, and behaves as its "Behaviour" list says.
    - A saved override shows `Until <time> UTC` or `No expiry`. Choosing `Never` sends `null`; a new override sends 5 minutes and 12 hours unless the user changes them.
    - With the switch off there is no "Poll more often" or "Change" button, an existing override is marked paused, and "Use default schedule" is still offered.
    - An invalid custom value shows `Enter a whole number of <minutes|hours> from <min> to <max>` and calls no API.
    - `WorkloadCard` renders the control only when `polling` is given, in the place the design names. Without it the card is unchanged and the existing `WorkloadCard.test.tsx` tests pass unchanged.
    - `Home` loads the overrides once in its own effect, gives each card its matching override and the limits, reloads them after a change, and renders the cards without the control when loading fails. The existing `Home.test.tsx` tests pass with only `getPollOverrides` added to the mock.
    - The CSS rules in the design are in `frontend/public/style.css`.
    - The fourteen tests listed for `PollOverrideControl.test.tsx`, the one for `WorkloadCard.test.tsx` and the two for `Home.test.tsx` are added.
  - _Requirements: R1.1, R2.1, R3.1, R4.2, R4.3, R9.1, R9.2, R9.3, R9.4, R9.5, R9.6_

- [ ] 9. Document per-workload polling
  - Agent: `backend-dev` · Depends on: 5, 6, 8
  - Scope: `docs/workload_polling.md` (new), `docs/SUMMARY.md`, `docs/configuration.md`, `README.md`
  - Design: "R11 Docs"; `requirements.md` "Operational notes"
  - Acceptance:
    - `docs/workload_polling.md` covers every point listed in the design, with the API JSON, status codes and error texts as implemented.
    - `docs/SUMMARY.md` lists it after Workload Annotations.
    - `docs/configuration.md` has `poll_overrides_enabled = true` in the `[system]` example and a `#### poll_overrides_enabled` section after `digest_check_enabled`, as the design says.
    - `README.md` has the features bullet in the design.
    - No code file changes.
  - _Requirements: R11.1, R11.2, R11.3_
