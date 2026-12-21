# Requirements: 01 Digest change notifications

SlackWatch tracks workloads by the version in their image tag. A tag is only a
name: a registry can serve a different image under the same tag after a
rebuild, a base-image patch or a re-push. Today SlackWatch cannot see that.

This spec keeps version tags as the way updates are tracked and upgraded. It
adds a second, independent signal: SlackWatch records the digest the registry
serves for each watched `image:tag`, and tells the user when that digest
changes while the tag stays the same.

It only notifies. It never commits, restarts or pins anything.

Terms used below:

- **Registry digest**: the `sha256:<hex>` the registry serves for the
  workload's `image:tag` now. For a multi-arch image this is the digest of the
  image index.
- **Running digest**: the `sha256:<hex>` the pod reports in
  `status.containerStatuses[].imageID`.
- **Observation**: a stored row saying "for this workload and this image
  string, the registry served this digest".

## R1 Look up the registry digest of a tag

- R1.1 For an image reference that has a tag, the lookup returns the digest
  the registry serves for that tag as `sha256:<hex>`. It asks for the manifest
  digest only and downloads no layers.
- R1.2 A reference with both a tag and a digest (`repo:1.2.3@sha256:…`) is
  looked up by its tag. A reference with a digest and no tag returns no digest
  and no error, because nothing can move under it.
- R1.3 A rate-limited lookup (HTTP 429) slows the shared per-registry pace and
  is retried, with the same limits as a tag page. A retry-after hint above the
  maximum pace gives up at once.
- R1.4 A lookup that fails returns an error message. It never panics.

## R2 Read what the pod runs

- R2.1 A workload carries the running digest of its first container: the
  `sha256:<hex>` after `@` in that container's `imageID`. It is absent when the
  pod has no status for the container or the `imageID` has no `@sha256:` part.
- R2.2 The workload's current version is the tag of its image for
  `repo:1.2.3`, `registry:5000/repo:1.2.3` and `repo:1.2.3@sha256:…`, and
  `latest` when the image has no tag.
- R2.3 A workload carries the value of its `slackwatch.digest` annotation.

## R3 Switches

- R3.1 `system.digest_check_enabled` is a boolean setting, `true` when absent.
  When it is `false` no digest is looked up, no observation is stored and no
  digest notification is sent, for any workload.
- R3.2 The pod annotation `slackwatch.digest` turns the check off for one
  workload with `off`, `none`, `false` or `disabled`. With `notify`, `on`,
  `true`, an empty value or no annotation the check runs.
- R3.3 Any other annotation value is reported in the workload's error field
  when that field is empty, and the digest check is skipped for that workload.
  The result of the tag scan is unchanged.

## R4 Detect a change

- R4.1 The first registry digest seen for a workload (name, namespace) and
  image string is stored as its baseline. Nothing is notified.
- R4.2 When the registry digest differs from the latest observation for the
  same workload and image string, a change is stored with the previous digest,
  and it is notified.
- R4.3 A scan that sees the same digest as the latest observation stores
  nothing and notifies nothing, so one change is notified once.
- R4.4 A different image string, for example after a tag upgrade, starts a new
  baseline.
- R4.5 A failed lookup stores nothing, notifies nothing and leaves the result
  of the tag scan and the workload's error field unchanged.
- R4.6 A workload's digest status is one of:
  - `Unknown`: no registry digest was looked up for it in this scan.
  - `Changed`: the latest observation is a change, and the pod has not picked
    the new image up.
  - `Unchanged`: every other case.

  The pod has picked the new image up when its running digest equals the
  registry digest, or when its running digest is known and differs from the
  running digest stored with the change.
- R4.7 A workload whose latest observation is a change carries the time that
  change was observed.
- R4.8 The digest check never changes whether an update is available, the
  latest version, or the auto-upgrade target of a workload.

## R5 Notify

- R5.1 After a scan with one or more changes, SlackWatch sends ntfy messages
  listing them, at most 10 changes per message, separate from the "Update
  Available" message, with low priority and no action buttons.
- R5.2 Each change is one line with the workload name, the image string, the
  first 12 hex characters of the previous and of the new digest, and whether
  the pods run the old build, run the new build, or neither is known.
- R5.3 With no change, or with ntfy not configured, nothing is sent.
- R5.4 A message that cannot be sent is logged. The scan still finishes and
  its results are stored.

## R6 Show it

- R6.1 `GET /api/workloads` returns `registry_digest`, `running_digest`,
  `digest_status` and `digest_changed_at` for each workload. A request body
  without these fields is still accepted by `POST /api/workloads/update` and
  `POST /api/workloads/upgrade`.
- R6.2 A workload card shows the first 12 hex characters of the registry
  digest when there is one, with the full digest as the element's `title`.
- R6.3 A workload card shows a "Rebuilt upstream" badge when the digest status
  is `Changed`, with the date the change was detected.
- R6.4 A workload without these fields renders as it does today.

## R7 Document it

- R7.1 `docs/workload_annotations.md` describes `slackwatch.digest`, its
  values and what a notification means.
- R7.2 `docs/configuration.md` describes `system.digest_check_enabled`.
- R7.3 `README.md` lists the feature.

## Not in this spec

- Committing a digest pin (`repo:tag@sha256:…`) to the GitOps repository.
- Restarting or rolling out workloads.
- Registry credentials. Lookups are anonymous, like the tag scan, so a private
  image fails the digest lookup the way it fails the tag scan.
- Resolving the platform manifests inside a multi-arch index.
- Treating a digest change as an update for workloads on `latest` or other
  non-version tags. They get the same notification as every other workload.

## For the owner

- `CLAUDE.md` lists the annotations and is owner-only. Add `slackwatch.digest`
  and `system.digest_check_enabled` to it after task 9.
- `k8s/fleet/slackwatch/config/config.toml` is owned by no role. The check is
  on by default; add `digest_check_enabled = false` there only to turn it off.
- A restart picks a re-pushed image up only with `imagePullPolicy: Always`, or
  on a node that has no cached copy of the tag. The notification says so.
- The project has no `spec-sync` workflow, so the tickets for these tasks were
  opened by hand in the spec sync's format, and the boxes in `tasks.md` are not
  ticked automatically.
