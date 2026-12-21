# Tasks: 01 Digest change notifications

## Rules for every task

- The digest check is an addition beside the tag scan. No task changes whether
  an update is available, the latest version, the auto-upgrade target, or how
  tags are fetched, filtered or compared. Every existing test keeps passing
  unchanged.
- It only notifies. No task commits to a GitOps repository, restarts a
  workload or writes to the cluster.
- A failure in the digest check never fails a scan and never panics: it is
  logged and the workload's digest status stays `Unknown`.
- Digests, image strings and annotation values come from registries and from
  the cluster. They are compared, stored and shown. Never put them into a
  command, a file path or SQL text: SQL uses bound parameters.
- Tests never reach a real registry, cluster, ntfy server or Git remote.
  Database tests use `Connection::open_in_memory()` through the `_with(conn, …)`
  functions. Tests that touch the global `PACES` map use a registry name of
  their own, so they pass in any order.
- No new dependency. `oci-distribution`, `k8s-openapi`, `rusqlite`, `chrono`
  and `strum` already provide what is needed.
- Do not change `fetch_tags_page`, `collect_tag_pages`, `parse_version_loose`
  or `src/gitops/mod.rs` beyond a test fixture that needs the new `Workload`
  fields.
- New `Workload` fields have `#[serde(default)]`. Existing `workloads` columns
  keep their positions; new columns are added with `add_column_if_missing` and
  read by name.
- Code passes `cargo clippy --locked --all-targets -- -D warnings` with no new
  `#[allow(...)]`.
- Use the names, signatures, texts and test names in `design.md` exactly; later
  tasks and the frontend rely on them.
- Do not touch `.kiro/**`, `.github/**`, `scripts/check.sh`, `CLAUDE.md` or
  `k8s/**`. What they need is listed under `## For the owner` in
  `requirements.md`.
- Stay under `max_changed_lines` (1500) in `.github/agents.json`; one concern
  per task.

- [ ] 1. Add the digest types and fields to the model and the workloads table
  - Agent: `backend-dev` · Depends on: none
  - Scope: `src/models/mod.rs`, `src/database/client.rs`, and the places that build a `Workload`: `src/services/workloads.rs`, `src/kubernetes/client.rs`, and the test fixtures in `src/gitops/mod.rs` and `src/notifications/ntfy.rs`
  - Design: "Types"; "R4 Detect a change" > "Storage" (the `workloads` columns only, not the new table); "Tests" (rows `src/models/mod.rs` and the first two tests of `src/database/client.rs`)
  - Acceptance:
    - `DigestStatus`, `DigestObservation`, `RunningState`, `DigestChange` and `short_digest` exist in `src/models/mod.rs` as in the design.
    - `Workload` has `running_digest`, `registry_digest`, `digest_status`, `digest_changed_at` and `digest_policy`, each with `#[serde(default)]`.
    - `create_tables` adds `running_digest`, `registry_digest`, `digest_status` and `digest_changed_at` to `workloads` with `add_column_if_missing`, and is still idempotent on an old and on a migrated database.
    - `insert_workload` writes the four columns; `return_workload` and `return_all_workloads` read them by column name and set `digest_policy: None`.
    - `result_or_error` and `evaluate_tags` carry all five fields over from the workload they are given; `create_workload_from_pod` sets them to `None` / `DigestStatus::Unknown` for now.
    - Tests added: `workload_without_digest_fields_still_deserializes`, `digest_status_round_trips_as_text`, `short_digest_cuts_to_twelve_hex`, `short_digest_keeps_short_or_unprefixed_values` in `src/models/mod.rs`; `migrates_schema_and_reads_digest_columns`, `digest_columns_round_trip_through_insert` in `src/database/client.rs`.
  - _Requirements: R6.1, R4.6, R4.7_

- [ ] 2. Store digest observations in SQLite
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/database/client.rs`
  - Design: "R4 Detect a change" > "Storage" (the `digest_observations` table and its functions); "Tests" (the last three tests of `src/database/client.rs`)
  - Acceptance:
    - `create_tables` creates `digest_observations` with the columns in the design, and stays idempotent.
    - `latest_digest_observation` and `record_digest_observation` exist with `_with(conn, …)` twins, bind every value as a parameter, and store `None` as `NULL`.
    - `latest_digest_observation` returns the row with the highest id for the given name, namespace and image, and `None` when there is none.
    - Tests added in `src/database/client.rs`: `latest_digest_observation_is_none_when_empty`, `latest_digest_observation_returns_newest_for_same_image`, `digest_observations_are_kept_apart_by_workload_and_image`.
  - _Requirements: R4.1, R4.2, R4.4_

- [ ] 3. Look up the registry digest of an image tag
  - Agent: `backend-dev` · Depends on: none
  - Scope: `src/repocheck/mod.rs`
  - Design: "R1 Look up the registry digest of a tag" and its "Pacing and retries"; "Tests" (row `src/repocheck/mod.rs` and the notes on `PACES` and on sleeping)
  - Acceptance:
    - `get_digest_for_image(image)` returns `Ok(Some(digest))` for a tagged reference, `Ok(None)` for a digest-only reference, and `Err(message)` for a reference that does not parse or a failed lookup, with the message built by `describe_fetch_error`.
    - A reference with a tag and a digest is looked up through a tag-only `Reference`.
    - `digest_with_retries` follows the design: shared `Pace`, `REQUEST_TIMEOUT`, retry on 429 up to `MAX_RATE_LIMIT_RETRIES`, give up at once on a retry-after hint above `MAX_PACE`, other errors returned at once.
    - `fetch_tags_page` and `collect_tag_pages` are unchanged.
    - Tests added in `src/repocheck/mod.rs`: `digest_lookup_returns_digest_on_success`, `digest_lookup_retries_once_after_rate_limit`, `digest_lookup_returns_other_errors_at_once`, `digest_lookup_gives_up_on_long_retry_after`, `digest_only_reference_has_no_tag_to_look_up`. Each uses its own registry name and none sleeps longer than a second.
  - _Requirements: R1.1, R1.2, R1.3, R1.4_

- [ ] 4. Read the running digest, the tag and the digest annotation from the pod
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/kubernetes/client.rs`
  - Design: "R2 Read what the pod runs"; "Tests" (row `src/kubernetes/client.rs` and the note on building a `Pod`)
  - Acceptance:
    - `image_tag`, `digest_in_image_id` and `running_digest_of` exist and give the results in the two tables of the design.
    - `create_workload_from_pod` sets `current_version` with `image_tag`, `running_digest` with `running_digest_of` for the first container, and `digest_policy` from the `slackwatch.digest` annotation.
    - A pod without the annotation or without container statuses still becomes a workload, with those fields `None`.
    - Tests added in `src/kubernetes/client.rs`: `image_tag_handles_ports_digests_and_missing_tags`, `digest_in_image_id_accepts_only_repo_digests`, `running_digest_of_matches_container_by_name`, `running_digest_of_is_none_without_status`.
  - _Requirements: R2.1, R2.2, R2.3_

- [ ] 5. Add the digest switch, the annotation policy and the change evaluation
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/config.rs`, `src/services/digest.rs` (new), `src/services/mod.rs`
  - Design: "R3 Switches"; "R4 Detect a change" > "Evaluating"; "Tests" (row `src/config.rs`, and from row `src/services/digest.rs` the `policy_*` and `evaluate_*` tests)
  - Acceptance:
    - `System` has `digest_check_enabled`, `true` when absent from the config and in `System::default()`, and settable to `false` from a config file.
    - `DigestPolicy` parses the values in the design table; an unknown value gives the error text in the design.
    - `evaluate_digest` returns the status, `changed_at` and `record` of cases A to F in the design, with "picked up" as defined there. It is a pure function: no I/O, no clock.
    - Tests added: `test_digest_check_enabled_defaults_and_overrides` in `src/config.rs` (using `TEST_MUTEX` and `clear_env` like its neighbours); in `src/services/digest.rs` `policy_parses_known_values`, `policy_rejects_unknown_value`, `evaluate_case_a_no_registry_digest`, `evaluate_case_b_first_digest_is_baseline`, `evaluate_case_c_new_digest_is_change`, `evaluate_case_d_baseline_unchanged`, `evaluate_case_e_change_picked_up`, `evaluate_case_f_change_not_picked_up`, `evaluate_change_already_running_new_build_is_unchanged`.
  - _Requirements: R3.1, R3.2, R4.1, R4.2, R4.3, R4.6, R4.7_

- [ ] 6. Build and send the digest change notification
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/notifications/ntfy.rs`
  - Design: "R5 Notify"; "Tests" (row `src/notifications/ntfy.rs`)
  - Acceptance:
    - `build_digest_payloads(changes, topic)` returns one payload per 10 changes with the title, message lines, closing note, tag, low priority and Markdown flag in the design, and no actions.
    - Each line ends as the design says for `OnOldBuild`, `OnNewBuild` and `Unknown`, and shows digests through `short_digest`.
    - `send_digest_notification` sends nothing for an empty list, returns `Ok(())` when ntfy is not configured, and logs a failed send without returning it.
    - `send_batch_notification`, `build_batch_payloads` and `notify_commit` are unchanged.
    - Tests added in `src/notifications/ntfy.rs`: `digest_payload_lists_each_change_with_short_digests`, `digest_payload_running_state_suffixes`, `digest_payloads_chunk_at_ten`, `digest_payload_has_low_priority_and_no_actions`.
  - _Requirements: R5.1, R5.2, R5.3, R5.4_

- [ ] 7. Run the digest check in every scan
  - Agent: `backend-dev` · Depends on: 2, 3, 4, 5, 6
  - Scope: `src/services/digest.rs`, `src/services/workloads.rs`
  - Design: "R4 Detect a change" > "Running the check" and "Calling it from the scan"; "Tests" (the four `check_*` tests and the note on them)
  - Acceptance:
    - `DigestCache` and `check_digest` exist in `src/services/digest.rs` and follow steps 1 to 8 of the design, including what each early return leaves on the workload.
    - `fetch_and_update_all_watched` and `update_single_workload` read the switch once, call `check_digest` after the tag scan and before `store_scan`, and pass the collected changes to `finish_scan`.
    - `finish_scan` sends the digest notification after the update notification, only when there are changes, and logs a failure.
    - A workload whose tag scan failed still goes through `check_digest`, and its tag-scan error is kept.
    - `update_available`, `latest_version` and `auto_upgrade_target` are the same with the check on and off.
    - Tests added in `src/services/digest.rs`: `check_is_skipped_when_disabled`, `check_is_skipped_when_policy_is_off`, `check_reports_invalid_policy_in_empty_error`, `check_keeps_existing_error_on_invalid_policy`.
  - _Requirements: R3.1, R3.2, R3.3, R4.1, R4.2, R4.3, R4.5, R4.8, R5.1, R5.3_

- [ ] 8. Show the digest and the rebuilt badge on the workload card
  - Agent: `frontend-dev` · Depends on: 1
  - Scope: `frontend/src/types.ts`, `frontend/src/components/WorkloadCard.tsx`, `frontend/public/style.css`, `frontend/src/__tests__/WorkloadCard.test.tsx` (new)
  - Design: "R6 Show it" > "Frontend"; "Tests" (row `frontend/src/__tests__/WorkloadCard.test.tsx`)
  - Acceptance:
    - `Workload` in `frontend/src/types.ts` has the four optional fields in the design.
    - A card with `registry_digest` shows `Digest: <first 12 hex>` in an element with class `workload-digest` whose `title` is the full digest.
    - A card with `digest_status` `Changed` shows `Rebuilt upstream · detected <YYYY-MM-DD>`, or `Rebuilt upstream` when `digest_changed_at` is missing, in an element with class `digest-changed`. Other statuses show no badge.
    - A card without the new fields renders exactly as before; the existing `Home.test.tsx` passes unchanged.
    - `.digest-changed` and `.workload-digest` exist in `frontend/public/style.css` as in the design.
    - Tests added in `frontend/src/__tests__/WorkloadCard.test.tsx`: `shows the short registry digest with the full digest as title`, `shows the rebuilt badge with the detection date when Changed`, `shows the rebuilt badge without a date when digest_changed_at is missing`, `shows no badge when Unchanged`, `renders without digest fields`.
  - _Requirements: R6.2, R6.3, R6.4_

- [ ] 9. Document the digest check
  - Agent: `backend-dev` · Depends on: 7
  - Scope: `docs/workload_annotations.md`, `docs/configuration.md`, `README.md`
  - Design: "R7 Document it"; "R3 Switches" > "The annotation" (the value table); "R5 Notify" (the message)
  - Acceptance:
    - `docs/workload_annotations.md` has a `### slackwatch.digest` section with the value table, the baseline-on-first-scan rule, the meaning of the three line endings in the notification, the `imagePullPolicy` note and the private-image limit.
    - `docs/configuration.md` shows `digest_check_enabled = true` in the `[system]` example and has a `#### digest_check_enabled` section after `auto_upgrade_enabled`, with its default and the `SLACKWATCH_SYSTEM.DIGEST_CHECK_ENABLED` override.
    - `README.md` lists the feature in one bullet.
    - No code file changes.
  - _Requirements: R7.1, R7.2, R7.3_
