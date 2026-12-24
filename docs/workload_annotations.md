# Workload Annotations

Only workloads with the annotation `slackwatch.enabled` set to `true` will be watched by slackwatch.

Additional annotations can be set to customize the behavior of slackwatch for a given workload.

## Main annotations

### `slackwatch.enabled`
description: Set to `true` to enable slackwatch for this workload. If this annotation is not present or set to `false`, slackwatch will not watch this workload.


### `slackwatc.include`
description: A comma-seperated list of regex patterns to apply to tags. Only tags which match will be evaluated by slackwatch.

### `slackwatch.exclude`
description: A comma-seperated list of regex patterns to apply to tags. Tags which match will be ignored by slackwatch during evaluation.

### `slackwatch.digest`
description: Checks whether the image tag now points to a different build in the registry, such as when a tag is re-pushed. This is separate from the version-tag update check.

The first scan records the registry digest as a baseline and does not notify. A later scan notifies when the digest behind the same tag changes. Each change is notified once.

| Value | Effect |
|-------|--------|
| absent, empty, `notify`, `on`, `true` | Enable the digest check (default) |
| `upgrade` | Enable the digest check, and commit each new build to the GitOps repo (see below) |
| `off`, `none`, `false`, `disabled` | Disable the digest check for this workload |
| anything else | Invalid: the value is reported in the workload's error field when that field is empty, and the digest check is skipped |

Values are trimmed and case-insensitive.

The notification line for each change ends according to what the pods are running:

| Line ending | Meaning |
|-------------|---------|
| `— pods still run the old build` | The pods still run the build that was replaced. |
| `— pods already run the new build` | The pods already run the rebuilt image. |
| no suffix | SlackWatch could not determine which build the pods run. |

Notes:
- A restart pulls the new build only with `imagePullPolicy: Always` or on a node without a cached copy of the tag.
- Private images need registry credentials: see [Private registries](configuration.md#private-registries).

#### Redeploy when a tag is rebuilt

With `slackwatch.digest: "upgrade"`, SlackWatch redeploys a workload when its tag points to a new build. This is the auto-upgrade for tags that are not versions, such as `latest` or `dev`, and it works for version tags too. It commits the image as `repo:latest@sha256:…` to the GitOps repo, and your GitOps tool rolls it out. The digest makes the cluster pull exactly that build, whatever the `imagePullPolicy`.

It requires `slackwatch.repo` to match a `[[gitops]]` entry, and in the workload's directory a Deployment or StatefulSet manifest, or a Helm values file with `repository` and `tag` side by side, that uses the same image and tag. For a Helm release the annotations go on the pods, usually through the chart's `podAnnotations` value. Containers on another tag of the same image are not changed.

```yaml
metadata:
  annotations:
    slackwatch.enable: "true"
    slackwatch.repo: "my-gitops-repo"
    slackwatch.directory: "apps/my-app"
    slackwatch.include: "^latest$"
    slackwatch.digest: "upgrade"
```

- The redeploy happens on the first scan after the rebuild, so its delay depends on `system.schedule`.
- If the pod already runs an older build when you add the annotation, the next scan upgrades it. Otherwise nothing is committed until the next rebuild.
- If you roll back by hand, SlackWatch leaves the workload there until the tag is rebuilt again.
- A workload on `latest` is still offered version tags as updates. `slackwatch.include: "^latest$"` turns that off, and does not affect the digest check.
- When a scan also finds a version to auto-upgrade to (`slackwatch.autoupgrade`), the version wins. If you roll that version back by hand, rebuilds are not applied either until a newer version is out or you remove `slackwatch.autoupgrade`.
- Some registries delete a build once its tag moves on. Until the next scan, a pod moved to a node without a cached copy may then fail to pull the old build.
- To stop, remove the annotation and delete the `@sha256:…` part from the manifest. While it is there, the workload stays on that build.
- [`system.auto_upgrade_enabled = false`](configuration.md#auto_upgrade_enabled) pauses the commits; the notifications continue.


## If using automated gitops commits

### `slackwatch.repo`
description: The name of the gitops configuration to use for syncing changes. This should match the `name` field in the gitops configuration.

### `slackwatch.directory`
description: The directory which your application deployment files are located, within your repo. By default it expects the name of the workload to match the directory name. Slackwatch will walk subdirectories below this directory to find deployment files containing the expected tag. This is only used when `slackwatch.repo` is defined.

### `slackwatch.autoupgrade`
description: Opt this workload into automatic upgrades. On every scan, SlackWatch picks the highest tag the policy allows and commits it to the GitOps repo (the same commit the **Upgrade** button makes). Requires `slackwatch.repo` to match a `[[gitops]]` entry. Tags filtered out by `slackwatch.include` / `slackwatch.exclude` are never auto-applied.

| Value | Auto-applies | From `1.2.3` with `1.2.9`, `1.4.0`, `2.0.0` published |
|-------|--------------|------------------------------------------------------|
| `patch` | newer patch releases within the same `major.minor` | `1.2.9` |
| `minor` | newer minor/patch releases within the same major | `1.4.0` |
| `major` (aliases `all`, `true`) | any newer release | `2.0.0` |
| `none` (aliases `false`, `off`, or annotation absent) | nothing — notify only (default) | — |

Notes:
- The policy selects the best version *within* its range, so a `minor` workload still moves to `1.4.0` even though `2.0.0` exists. The larger update is still shown in the UI and the ntfy notification for a manual upgrade.
- Pre-release tags (e.g. `1.3.0-rc.1`, `1.2.4-alpine`) are only auto-applied if the workload already runs a pre-release.
- Workloads whose current tag isn't a version (e.g. `latest`) are never auto-upgraded by this annotation. Use [`slackwatch.digest: "upgrade"`](#redeploy-when-a-tag-is-rebuilt) to redeploy them when the tag is rebuilt.
- Versions are compared literally: for `0.x` images, `minor` allows `0.3.0 → 0.9.0`. Use `patch` if minor bumps of a `0.x` image may be breaking.
- Each auto-upgraded tag is committed only once per workload, even while your GitOps tool is still rolling it out. If you roll a workload back, SlackWatch won't re-apply that same tag — only a newer one.
- An invalid value is shown as an error on the workload card and auto-upgrade is skipped; scanning works as normal.
- All auto-upgrades can be paused globally with [`system.auto_upgrade_enabled = false`](configuration.md#auto_upgrade_enabled).

Example:
```yaml
metadata:
  annotations:
    slackwatch.enable: "true"
    slackwatch.repo: "my-gitops-repo"
    slackwatch.directory: "apps/jellyfin"
    slackwatch.autoupgrade: "minor"
```
