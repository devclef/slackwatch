# Design: 02 Digest auto-upgrade

## Overview

The scan and the digest check of spec 01 stay as they are. The new work is in
`finish_scan`, next to the version auto-upgrade:

    tag scan ─▶ digest check ─▶ store ─▶ finish_scan
                                          ├─ version target?  ─▶ apply_auto_upgrade (unchanged)
                                          ├─ else digest target? ─▶ apply_digest_upgrade (new)
                                          │                          └─ run_digest_pin: clone, edit, commit, push
                                          ├─ update notification (unchanged)
                                          └─ digest notification, without the changes just committed

| Piece | File |
|---|---|
| `DigestPolicy::Upgrade`, `digest_upgrade_target` | `src/services/digest.rs` |
| `is_sha256_digest` | `src/models/mod.rs` |
| `digest_policy` column, `last_applied_image` | `src/database/client.rs` |
| `pinned_image`, `edit_images`, `run_digest_pin` | `src/gitops/mod.rs` |
| `apply_digest_upgrade` | `src/services/auto_upgrade.rs` |
| Wiring, `without_upgraded` | `src/services/workloads.rs` |
| Badge and type | `frontend/src/components/WorkloadCard.tsx`, `frontend/src/types.ts` |

No new crate and no new setting.

### Why a pin

A GitOps tool acts only when a manifest changes, and a rebuild does not change
`repo:latest`. The alternatives were:

- **Restart through the Kubernetes API.** Needs write access to the cluster,
  which SlackWatch does not use today, depends on `imagePullPolicy: Always`,
  and leaves no trace in Git.
- **Commit a changed pod annotation.** Rolls the pods out, but also depends on
  `imagePullPolicy`, and reverting the commit does not bring the old image
  back.
- **Commit a pin (chosen).** Exactly the detected image is pulled whatever the
  pull policy is, Git shows what ran when, and `git revert` is a rollback.

### Why the target compares state

Observations are keyed by the image string, so each pin starts a new baseline.
If the tag moves again while a pin rolls out, that newer digest is recorded as
the baseline and never reported as a change. The target is therefore computed
from what the workload runs and what the registry serves now, not from the
`DigestChange` event.

## R1 Opt in

In `src/services/digest.rs`:

```rust
pub enum DigestPolicy {
    Notify,
    /// Check, notify, and commit the new digest to the GitOps repository.
    Upgrade,
    Off,
}
```

| Value (trimmed, case-insensitive) | Policy |
|---|---|
| absent, `""`, `notify`, `on`, `true` | `Notify` |
| `upgrade` | `Upgrade` |
| `off`, `none`, `false`, `disabled` | `Off` |
| anything else | `Err("Invalid slackwatch.digest value '<value>': expected notify, upgrade or off")` |

`on` and `true` stay `Notify`: a workload that has them today must not start
committing. `check_digest` treats `Upgrade` like `Notify`; nothing else in it
changes. The existing tests that assert the old error text are updated to the
new text.

## R2 Decide when to upgrade

In `src/models/mod.rs`, next to `short_digest`:

```rust
/// Whether `digest` is `sha256:` followed by exactly 64 ASCII hex digits.
pub fn is_sha256_digest(digest: &str) -> bool
```

In `src/services/digest.rs`, a pure function called after `check_digest`:

```rust
/// The registry digest this workload should be pinned to, if its
/// `slackwatch.digest` policy is `upgrade` and it is not there yet.
pub fn digest_upgrade_target(workload: &Workload) -> Option<String>
```

`r` is `workload.registry_digest`; `pin` is `Reference::digest()` of
`Reference::try_from(workload.image)`. Checked in this order:

| # | Condition | Result |
|---|---|---|
| A | policy is not `Ok(Upgrade)` | `None` |
| B | `r` is `None`, or not `is_sha256_digest` | `None` |
| C | the image does not parse, or its `tag()` is `None` | `None` |
| D | `pin` is `Some(p)` | `None` if `p == r`, else `Some(r)` |
| E | no pin, running digest is `Some(d)` | `None` if `d == r`, else `Some(r)` |
| F | no pin, running digest is `None` | `Some(r)` if `digest_status` is `Changed`, else `None` |

`Reference` gives `latest` for an image with neither tag nor digest, so
`nginx` passes case C.

In case D the running digest is ignored on purpose. Some runtimes report a
platform digest rather than the index digest the registry serves. Such a
workload gets at most one unneeded pin through case E and is stable from then
on.

With `system.digest_check_enabled = false`, `check_digest` leaves
`registry_digest` at `None`, so case B gives R5.3.

## R3 Commit the pin

All in `src/gitops/mod.rs`. This code commits to other people's repositories:
keep the version path's results as they are.

### The image string

```rust
/// `<repository>:<tag>@<digest>` for the tag `image` follows. `None` when
/// `image` has no tag to follow or `digest` is not a sha256 digest.
pub(crate) fn pinned_image(image: &str, digest: &str) -> Option<String>
```

The repository is `extract_base_image(image)`, so it is written the way the
manifest writes it (`nginx`, not `docker.io/library/nginx`). The tag is
`Reference::try_from(image).tag()`.

| `image` | Result for digest `D` |
|---|---|
| `ghcr.io/org/app:dev` | `ghcr.io/org/app:dev@D` |
| `ghcr.io/org/app:dev@<old>` | `ghcr.io/org/app:dev@D` |
| `registry.local:5000/app:latest` | `registry.local:5000/app:latest@D` |
| `nginx` | `nginx:latest@D` |
| `ghcr.io/org/app@<old>` | `None` |

### Editing the manifests

Move the search path selection and the file loop of `edit_files` into
functions that both paths use:

```rust
/// The directory of the workload's manifests in the clone: the
/// `slackwatch.directory` value, or the workload name when it is absent or empty.
fn manifest_dir(local_path: &Path, workload: &Workload) -> PathBuf

struct ImageEdit<'a> {
    base_image: &'a str,
    /// Only containers following this tag; `None` for every tag.
    only_tag: Option<&'a str>,
    new_image: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct EditCount {
    /// Containers the edit applies to.
    matched: usize,
    /// Those whose image string was different before.
    changed: usize,
}

fn edit_images(dir: &Path, edit: &ImageEdit) -> EditCount
```

- A container matches when `extract_base_image(container_image) == base_image`
  and, with `only_tag: Some(t)`,
  `Reference::try_from(container_image).is_ok_and(|r| r.tag() == Some(t))`.
- A file is written only when a container in it changed. Writing re-serialises
  the YAML, so a file that already has the image must not be touched.
- `edit_files(local_path, workload)` keeps its signature. It calls
  `edit_images` with `only_tag: None` and
  `new_image = "<base>:<latest_version>"`, and ignores the count.
- The parsing, the kinds handled and the file extension stay as they are.

### Helm values

```rust
fn edit_helm_values(contents: &str, edit: &ImageEdit) -> (String, EditCount)
```

`edit_images` calls it for each `.yaml` file when `only_tag` is set, before it
tries the manifest kinds, and skips those when it matched. It finds a
`repository:` line equal to `base_image` and the `tag:` line with the same
indentation in the same mapping, and replaces only the tag's text. It works on
lines, not on parsed YAML, because values files carry comments. A chart that
joins the two as `repository:tag` then renders the pinned image. Values that
keep the registry in a key of its own are not matched.

### The operation

```rust
/// Pin `workload`'s tag to `digest` in its GitOps repository. `Ok(true)` when
/// a commit was pushed, `Ok(false)` when the manifests already had the pin.
pub async fn run_digest_pin(workload: &Workload, digest: &str)
    -> Result<bool, Box<dyn Error + Send + Sync>>
```

1. `pinned_image(&workload.image, digest)`; `None` is
   `Err("cannot pin <image> to <digest>")`.
2. `load_settings()`, then the entry whose `name` equals
   `workload.git_ops_repo`. A missing entry is
   `Err("no [[gitops]] configuration named '<repo>'")`.
3. `delete_local_repo`, `clone_or_open_repo`, as `run_git_operations_internal`
   does. Do not log the access token.
4. `edit_images(&manifest_dir(…), …)` with `only_tag: Some(tag)`.
   - `matched == 0`:
     `Err("no Deployment, StatefulSet or Helm values in <directory> use <base>:<tag>")`,
     where `<directory>` is relative to the repository.
   - `changed == 0`: return `Ok(false)`.
5. `stage_changes`, `commit_changes`, `push_changes`.
6. `notify_commit` with a clone of the workload whose `latest_version` is
   `"<tag> (<short_digest>)"`, for example `latest (0123456789ab)`. Log an
   error; do not return it (R6.3).
7. Return `Ok(true)`.

`run_git_operations` and `run_git_operations_internal` do not change.

## R4 Do it once, and respect rollbacks

A digest upgrade writes the full pinned image as `to_version` in
`auto_upgrades`, for example `ghcr.io/org/app:latest@sha256:…`. Version
upgrades write a bare tag, so the two never collide, and no schema change is
needed.

In `src/database/client.rs`, with a `_with(conn, …)` twin:

```rust
/// The image of the newest successful digest upgrade of this workload whose
/// image starts with `prefix` (`<repository>:<tag>@`).
pub fn last_applied_image(name: &str, namespace: &str, prefix: &str)
    -> Result<Option<String>>
```

```sql
SELECT to_version FROM auto_upgrades
WHERE name = ?1 AND namespace = ?2 AND status = ?3
  AND substr(to_version, 1, length(?4)) = ?4
ORDER BY id DESC LIMIT 1
```

Use `substr`, not `LIKE`: `_` is common in repository names and is a wildcard
there. Do not use `auto_upgrade_already_applied`: it looks at every past
success, which would block R4.3.

| Applied so far | Registry | Manifest | Result |
|---|---|---|---|
| – | B | A | commit B |
| B | B | B, pods still on A | already applied |
| B | B | A, rolled back by hand | already applied |
| B | C | A or B | commit C |
| A, B | A | B | commit A |

## R5 Applying

In `src/services/auto_upgrade.rs`:

```rust
/// Pin `workload` to `digest` in its GitOps repo, unless auto-upgrades are
/// globally disabled or this digest is the last one applied for its tag.
pub async fn apply_digest_upgrade(workload: &Workload, digest: &str) -> AutoUpgradeOutcome
```

It holds `AUTO_UPGRADE_LOCK` and follows the order of `apply_auto_upgrade`:

1. `pinned_image`; `None` is a failure whose recorded target is `digest`.
2. Settings; `auto_upgrade_enabled` is `false` → `Disabled`.
3. `last_applied_image` with the prefix up to and including `@`; equal to the
   pinned image → `AlreadyApplied`. A database error is a failure.
4. The `slackwatch.repo` and `[[gitops]]` checks. Move them out of
   `apply_auto_upgrade` into a pure
   `fn check_gitops_repo(workload: &Workload, settings: &Settings) -> Result<(), String>`
   that both use, with the texts unchanged.
5. `run_digest_pin`:
   - `Ok(true)`: record a success, return `Applied`.
   - `Ok(false)`: record a success, return `AlreadyApplied`.
   - `Err(e)`: `fail(…, "GitOps operation failed: <e>")`.

Records use `record_auto_upgrade` with the pinned image as `to_version`.

### Calling it from the scan

In `finish_scan` in `src/services/workloads.rs`, the version branch stays as
it is and gains an `else` (R2.5):

```rust
} else if let Some(digest) = digest_upgrade_target(&workload) {
    if apply_digest_upgrade(&workload, &digest).await == AutoUpgradeOutcome::Applied {
        upgraded.push((workload.name.clone(), workload.namespace.clone(), workload.image.clone()));
    }
}
```

The workload then goes on to the `update_available` test as before: a rebuild
does not hide a version update.

With two pods of one workload, the first gives `Applied` and the second
`AlreadyApplied`, so there is one commit.

## R6 Notify

Before `send_digest_notification`, `finish_scan` filters the changes with a
pure function in the same file:

```rust
/// The changes not covered by a commit made in this scan.
fn without_upgraded(changes: Vec<DigestChange>, upgraded: &[(String, String, String)])
    -> Vec<DigestChange>
```

It drops a change whose name, namespace and image all equal an entry. Nothing
is sent when the list ends up empty. `src/notifications/ntfy.rs` does not
change.

## R7 Show it

Backend: `add_column_if_missing(conn, "workloads", "digest_policy", "TEXT")`
after `digest_changed_at`. `insert_workload_with` writes the value or `""`, and
`workload_from_row` reads it with `read_optional_text`. The doc comment on
`Workload::digest_policy` no longer says "Not stored in SQLite". Existing tests
in `src/database/client.rs` that assert `digest_policy` is `None` after storing
`Some("all")` now expect `Some("all")`; rows without the column still give
`None`.

Frontend:

- `frontend/src/types.ts`: `digest_policy?: string | null;` on `Workload`.
- `WorkloadCard.tsx`, after the existing auto-upgrade badge, when
  `workload.digest_policy?.trim().toLowerCase() === 'upgrade'`:
  `<div className="auto-upgrade-policy">Auto-upgrade: on rebuild</div>`.
  The CSS class exists already.

## R8 Document it

`docs/workload_annotations.md`:

- Add `upgrade` to the value table of `### slackwatch.digest`, and a paragraph:
  what is committed, that it needs `slackwatch.repo`, that a stale pod is
  upgraded on the first scan, rollbacks, R2.5, and how to unpin.
- Add the notes from "For the owner" in `requirements.md` about the schedule,
  registries that delete old images, and `slackwatch.include`.
- In `### slackwatch.autoupgrade`, make the note about `latest` point to
  `slackwatch.digest: "upgrade"`.
- Example:

  ```yaml
  metadata:
    annotations:
      slackwatch.enable: "true"
      slackwatch.repo: "my-gitops-repo"
      slackwatch.directory: "apps/my-app"
      slackwatch.include: "^latest$"
      slackwatch.digest: "upgrade"
  ```

`docs/configuration.md`: one sentence each in `auto_upgrade_enabled` (R5.2) and
`digest_check_enabled` (R5.3). `README.md`: extend the rebuild detection
bullet.

## Tests

| Area | Tests |
|---|---|
| `src/models/mod.rs` | `sha256_digest_needs_prefix_and_64_hex` |
| `src/services/digest.rs` | `policy_parses_upgrade`, `target_is_none_unless_policy_is_upgrade`, `target_needs_a_valid_registry_digest`, `target_is_none_without_a_tag`, `target_follows_pin_and_ignores_running_digest`, `target_compares_running_digest_when_unpinned`, `target_needs_a_change_when_running_digest_is_unknown` |
| `src/database/client.rs` | `digest_policy_round_trips_through_insert`, `last_applied_image_returns_newest_success`, `last_applied_image_ignores_failures_versions_and_other_tags`, `last_applied_image_treats_underscore_literally` |
| `src/gitops/mod.rs` | `pinned_image_keeps_repository_and_tag`, `pin_edits_only_containers_on_the_same_tag`, `pin_replaces_an_older_pin`, `pin_matches_untagged_image_as_latest`, `pin_leaves_file_untouched_when_already_pinned`, `pin_reports_no_match`, `pin_edits_helm_values_in_place`, `version_edit_leaves_helm_values_alone`, `version_edit_still_matches_every_tag_and_drops_the_pin` |
| `src/services/auto_upgrade.rs` | `gitops_repo_check_reports_missing_annotation_and_unknown_repo` |
| `src/services/workloads.rs` | `without_upgraded_drops_only_committed_changes` |
| `frontend/src/__tests__/WorkloadCard.test.tsx` | `shows the rebuild badge when digest_policy is upgrade`, `shows no rebuild badge for other digest policies` |

The `src/gitops/mod.rs` edit tests call `edit_images` on a
`tempfile::tempdir()`, as the existing test does. `run_digest_pin` and
`apply_digest_upgrade` need a remote and `data.db`, so they have no unit test;
their decisions are in the tested functions above.
