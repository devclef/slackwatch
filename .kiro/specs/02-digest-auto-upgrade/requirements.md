# Requirements: 02 Digest auto-upgrade

Spec 01 made SlackWatch notice when a registry serves a new image under the
same tag, and notify. `slackwatch.autoupgrade` cannot act on that: it compares
versions, so a workload on `latest` or `dev` is never auto-upgraded.

This spec lets a workload opt in to being redeployed when its tag is rebuilt.
SlackWatch commits the new digest to the GitOps repository as a pin,
`repo:latest@sha256:…`, and the GitOps tool rolls it out. The tag stays in the
image string, so SlackWatch keeps following it.

It is opt-in per workload. A workload without the new annotation value behaves
as it does today.

Terms, besides those of spec 01:

- **Pin**: the `@sha256:<hex>` part of an image string that also has a tag.
- **Digest upgrade**: committing a pin to the registry digest of the
  workload's current tag.
- **Version upgrade**: what `slackwatch.autoupgrade` does today.

## R1 Opt in

- R1.1 `slackwatch.digest: upgrade` turns digest upgrades on for a workload.
  The digest check runs and notifies as with `notify`.
- R1.2 Every value accepted today keeps its meaning. With no annotation the
  check only notifies.
- R1.3 An unknown value is reported as today, and the message names `upgrade`
  among the expected values.
- R1.4 It works for any tag, version tags included, and independently of
  `slackwatch.autoupgrade`. `slackwatch.include` and `slackwatch.exclude` do
  not affect it.

## R2 Decide when to upgrade

- R2.1 A workload whose image is pinned is upgraded when the pin differs from
  the registry digest.
- R2.2 A workload whose image is not pinned is upgraded when its running
  digest is known and differs from the registry digest. A pod that is already
  behind when the annotation is added is therefore upgraded by the next scan;
  one that is up to date is not touched until the next rebuild.
- R2.3 A workload whose image is not pinned and whose running digest is
  unknown is upgraded only when its digest status is `Changed`.
- R2.4 Nothing is upgraded when no registry digest was looked up, when the
  image has a digest and no tag, or when the registry digest is not `sha256:`
  followed by 64 hex digits.
- R2.5 When a scan finds a version upgrade target for a workload, it makes no
  digest upgrade for that workload.

## R3 Commit the pin

- R3.1 A digest upgrade sets the image of the matching containers to
  `<repository>:<tag>@<registry digest>` and pushes one commit with the
  configured commit message and identity.
- R3.2 A container matches when it has the same repository **and the same
  tag** as the workload, pinned or not. A container of the same repository on
  another tag is left alone. No tag means `latest`; an image with a digest and
  no tag never matches.
- R3.3 When no container matches, the upgrade fails with a message naming the
  image and the directory. Nothing is committed.
- R3.4 When every matching container already has the pin, nothing is committed
  and the upgrade counts as already applied.
- R3.5 Version upgrades, automatic and manual, select containers as they do
  today. They write `repo:<version>` without a pin.
- R3.6 A Helm values file counts too: a `repository:` and a `tag:` in the same
  mapping are treated as the image `<repository>:<tag>`. Only the tag's text
  changes, to `<tag>@<digest>`; comments and formatting stay.

## R4 Do it once, and respect rollbacks

- R4.1 Every commit and every failure is recorded in `auto_upgrades`.
- R4.2 A digest is not committed again while it is the last one successfully
  applied for the same workload, repository and tag. So a slow rollout causes
  no second commit, and a workload rolled back by hand stays there until the
  tag is rebuilt again.
- R4.3 A tag that moves from A to B and back to A is followed back to A.
- R4.4 A failed upgrade is tried again on the next scan.

## R5 Requirements and switches

- R5.1 A digest upgrade needs `slackwatch.repo` to name a `[[gitops]]` entry.
  Without it the upgrade fails with the same messages as a version upgrade.
- R5.2 `system.auto_upgrade_enabled = false` stops digest upgrades. The
  digest check still notifies.
- R5.3 `system.digest_check_enabled = false` stops digest upgrades, because
  nothing is looked up.

## R6 Notify

- R6.1 A committed digest upgrade sends the existing commit notification,
  with the tag and the first 12 hex characters of the digest as the version.
- R6.2 A change that this scan committed is left out of the "image rebuilt"
  notification. A change that was not committed, for any reason, stays in it.
- R6.3 A notification that cannot be sent does not turn a pushed commit into a
  failure.

## R7 Show it

- R7.1 `GET /api/workloads` returns the workload's `slackwatch.digest` value
  as `digest_policy`.
- R7.2 A workload card shows an "Auto-upgrade: on rebuild" badge when that
  value is `upgrade`. Other cards do not change.

## R8 Document it

- R8.1 `docs/workload_annotations.md` describes the value, with an example for
  a `latest` workload, and the consequences listed under "For the owner".
- R8.2 `docs/configuration.md` says that both global switches affect digest
  upgrades.
- R8.3 `README.md` mentions it.

## Not in this spec

- Restarting workloads through the Kubernetes API. See "Why a pin" in
  `design.md`.
- Workloads that are not managed through a `[[gitops]]` repository.
- Manifests the version upgrade cannot edit today: Kustomize
  `images:`, multi-document files, `.yml` files and kinds other than
  `Deployment` and `StatefulSet`. R3.3 makes these fail visibly in the log.
- Version upgrades in Helm values files.
- Containers other than the pod's first one, and private images, as in
  spec 01.
- An "Upgrade" button for a rebuild, in the UI or in ntfy.
- Reacting faster than the scan schedule, for example to a registry webhook.
- Showing failed upgrades on the workload card. Like version upgrades, they
  are recorded and logged.

## For the owner

- `CLAUDE.md` is owner-only. Add `slackwatch.digest`
  (`notify`, `upgrade`, `off`) to its annotation list.
- The redeploy happens on the first scan after the rebuild, so at most one
  interval of `system.schedule` later, plus the GitOps tool's sync time.
- Once pinned, the tag no longer floats by itself. After removing the
  annotation, delete the `@sha256:…` part from the manifest to go back.
- Some registries delete an image when its tag moves on. Until the next scan
  commits the new digest, a pod rescheduled to a node without a cached copy
  then fails to pull the old one.
- A workload on `latest` is still offered every version tag as an update.
  `slackwatch.include: "^latest$"` silences that.
- After a version upgrade is rolled back by hand, R2.5 also holds back digest
  upgrades until a newer version replaces the rolled-back target or the
  `slackwatch.autoupgrade` policy is removed.
- A version upgrade that finds no matching manifest still pushes an empty
  commit and records a success. R3.3 fixes this for digest upgrades only.
- The tasks were implemented together in one change, not through tickets.
