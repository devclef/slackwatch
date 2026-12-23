# Tasks: 02 Digest auto-upgrade

## Rules for every task

- Only a workload with `slackwatch.digest: upgrade` may be committed. For every
  other workload the scan, the commits and the notifications stay as they are.
- Version upgrades keep selecting containers and writing images as they do
  today. Do not change `run_git_operations`, `run_git_operations_internal`,
  `select_auto_upgrade_target` or `evaluate_digest`.
- Existing tests keep passing unchanged, except the assertions that `design.md`
  names: the `slackwatch.digest` error text and the stored `digest_policy`.
- A failure never fails a scan and never panics in new code: it is logged,
  recorded in `auto_upgrades`, and tried again on the next scan.
- Digests come from registries. Only a value that passes `is_sha256_digest` may
  reach a manifest. SQL uses bound parameters. Never log an access token.
- Nothing writes to the cluster.
- Tests never reach a real registry, cluster, ntfy server or Git remote, and
  never open `data.db`. Database tests use the `_with(conn, …)` functions on
  `Connection::open_in_memory()`.
- No new dependency and no new `#[allow(...)]`. Code passes
  `cargo clippy --locked --all-targets -- -D warnings`.
- Use the names, signatures, texts and test names in `design.md` exactly.
- Do not touch `.kiro/**`, `.github/**`, `scripts/check.sh`, `CLAUDE.md` or
  `k8s/**`.

- [x] 1. Add the `upgrade` policy and the digest upgrade target
  - Agent: `backend-dev` · Depends on: none
  - Scope: `src/services/digest.rs`, `src/models/mod.rs`
  - Design: "R1 Opt in"; "R2 Decide when to upgrade"; "Tests" (rows `src/models/mod.rs` and `src/services/digest.rs`)
  - Acceptance:
    - `DigestPolicy::Upgrade` is parsed from `upgrade` only; `on` and `true` are still `Notify`. The error text is the one in the design.
    - `check_digest` treats `Upgrade` like `Notify` and is otherwise unchanged.
    - `is_sha256_digest` and `digest_upgrade_target` exist, are pure, and give the results of cases A to F. Nothing calls `digest_upgrade_target` yet.
    - The seven tests listed for `src/services/digest.rs` and the one for `src/models/mod.rs` are added.
  - _Requirements: R1.1, R1.2, R1.3, R1.4, R2.1, R2.2, R2.3, R2.4, R5.3_

- [x] 2. Store the digest policy and read the last applied image
  - Agent: `backend-dev` · Depends on: none
  - Scope: `src/database/client.rs`, and the doc comment of `Workload::digest_policy` in `src/models/mod.rs`
  - Design: "R4 Do it once, and respect rollbacks"; "R7 Show it" (backend); "Tests" (row `src/database/client.rs`)
  - Acceptance:
    - `create_tables` adds `digest_policy` to `workloads` after `digest_changed_at` and stays idempotent on an old and on a migrated database.
    - The value is written and read back; an empty or missing value is `None`.
    - `last_applied_image` and its `_with` twin return the newest successful row whose `to_version` starts with the prefix, compared literally.
    - The four tests listed for `src/database/client.rs` are added.
  - _Requirements: R4.2, R4.3, R7.1_

- [x] 3. Commit a digest pin to the GitOps repository
  - Agent: `backend-dev` · Depends on: 1
  - Scope: `src/gitops/mod.rs`
  - Design: "R3 Commit the pin"; "Tests" (row `src/gitops/mod.rs`)
  - Acceptance:
    - `pinned_image` gives the results in the design table.
    - `edit_files` and the pin share `manifest_dir` and `edit_images`; `test_edit_files_does_not_clobber_substring_images` passes unchanged.
    - A pin changes only containers of the same repository and tag, and a file without a changed container is not rewritten.
    - `run_digest_pin` follows steps 1 to 7: no match is an error, nothing to change is `Ok(false)` without a commit, and a failed notification after a push is only logged.
    - The seven tests listed for `src/gitops/mod.rs` are added.
  - _Requirements: R3.1, R3.2, R3.3, R3.4, R3.5, R6.1, R6.3_

- [x] 4. Apply digest upgrades at the end of a scan
  - Agent: `backend-dev` · Depends on: 1, 2, 3
  - Scope: `src/services/auto_upgrade.rs`, `src/services/workloads.rs`
  - Design: "R5 Applying"; "R6 Notify"; "Tests" (rows `src/services/auto_upgrade.rs` and `src/services/workloads.rs`)
  - Acceptance:
    - `apply_digest_upgrade` follows steps 1 to 5 of the design under `AUTO_UPGRADE_LOCK` and records the full pinned image as `to_version`.
    - `check_gitops_repo` is used by both upgrade functions, with the messages unchanged; `apply_auto_upgrade` otherwise behaves as before.
    - `finish_scan` tries a digest upgrade only when the scan has no version target for the workload, and still lists its version update.
    - Only changes with an `Applied` outcome are left out of the digest notification.
    - Both listed tests are added.
  - _Requirements: R2.5, R4.1, R4.2, R4.3, R4.4, R5.1, R5.2, R6.2_

- [x] 5. Show the rebuild auto-upgrade badge on the workload card
  - Agent: `frontend-dev` · Depends on: 2
  - Scope: `frontend/src/types.ts`, `frontend/src/components/WorkloadCard.tsx`, `frontend/src/__tests__/WorkloadCard.test.tsx`
  - Design: "R7 Show it" (frontend); "Tests" (row `frontend/src/__tests__/WorkloadCard.test.tsx`)
  - Acceptance:
    - A card whose `digest_policy` is `upgrade`, ignoring case and surrounding spaces, shows `Auto-upgrade: on rebuild` with class `auto-upgrade-policy`, next to the version policy badge when there is one.
    - Every other card renders as before; existing tests pass unchanged.
    - Both listed tests are added.
  - _Requirements: R7.2_

- [x] 6. Document digest auto-upgrade
  - Agent: `backend-dev` · Depends on: 4
  - Scope: `docs/workload_annotations.md`, `docs/configuration.md`, `README.md`
  - Design: "R8 Document it"; `requirements.md` "For the owner"
  - Acceptance:
    - `docs/workload_annotations.md` has the `upgrade` value, the explanation, the notes and the example in the design, and the `slackwatch.autoupgrade` note about `latest` points to it.
    - `docs/configuration.md` says what each global switch does to digest upgrades.
    - `README.md` mentions it in the rebuild detection bullet.
    - No code file changes.
  - _Requirements: R8.1, R8.2, R8.3_
