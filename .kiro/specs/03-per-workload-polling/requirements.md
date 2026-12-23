# Requirements: 03 Per-workload polling

SlackWatch scans every watched workload on one cron schedule,
`system.schedule` (by default every 2 hours between 9am and 10pm). That suits
stable workloads. It is too slow for a workload the user is developing: a
pushed tag or a rebuilt `:dev` image is not noticed, notified or auto-upgraded
until the next full scan.

This spec lets the user give one workload a shorter polling interval from the
web UI, change it, and remove it so the workload goes back to the default
schedule only. An override ends by itself after 12 hours unless the user picks
another time or no expiry. The override adds scans of that one workload. It
never replaces or delays the full scan.

Terms:

- **Default schedule**: the full scan driven by `system.schedule`.
- **Polling override** (or override): a per-workload interval in whole
  minutes, with an optional expiry time, set from the UI and stored in SQLite.
- **Expiry**: the time at which an override is removed by itself. "No expiry"
  means it stays until the user removes it.
- **Override poll**: a scan of one workload started because its override is
  due. It is the same scan as the card's **Refresh** button.
- **Poller**: the background loop that starts override polls and removes
  expired overrides.
- **Workload key**: the namespace and the workload name (the pod's first
  container name), the same pair the scan already uses.

## R1 Set an override

- R1.1 From a workload card, the user can set a polling interval in whole
  minutes from 1 to 1440 (24 hours). The UI offers 1, 5, 15, 30 and 60 minutes
  and a custom value.
- R1.2 The override is stored in SQLite under the workload key, and survives a
  restart of SlackWatch.
- R1.3 An override can only be set for a workload that SlackWatch has stored at
  least one scan of.
- R1.4 Setting an override changes nothing about the default schedule. The
  workload stays in every full scan.
- R1.5 The first override poll starts on the poller's next tick, at most 15
  seconds after the override is saved, unless another override poll or a full
  scan is running (R5.2, R5.3).

## R2 Change an override

- R2.1 Saving a workload that has an override replaces its interval and its
  expiry. The creation time is kept.
- R2.2 After a change, the next override poll starts as in R1.5, and later
  polls follow the new interval.

## R3 Remove an override

- R3.1 Removing the override stops override polls of that workload. From then
  on it is scanned by the default schedule, the Refresh button and the ntfy
  re-scan, as today.
- R3.2 Removing an override that does not exist succeeds and changes nothing.
- R3.3 An override poll that is running when the override is removed or
  expires finishes, and does not bring the override back.

## R4 Expire

- R4.1 A new override expires 12 hours after it is saved, unless the user
  picks another time.
- R4.2 The user can pick 1, 4, 12 or 24 hours, 3 or 7 days, a custom number of
  whole hours from 1 to 720 (30 days), or no expiry.
- R4.3 The expiry is counted from the moment of saving. Saving an existing
  override again, for example to change its interval, sets a new expiry from
  that moment. Saving is therefore also how the user extends an override.
- R4.4 When its expiry time passes, the override is removed as in R3.1 within
  one poller tick (15 seconds), and the removal is logged. No override poll
  starts after the expiry time.
- R4.5 An override that has expired is not listed by the API, even before the
  poller removes it.
- R4.6 Expiry applies while the global switch is off (R7). The switch pauses
  polling; it does not stop the clock.
- R4.7 Removing an expired override never removes one the user saved again
  meanwhile.

## R5 Poll

- R5.1 An override poll scans the workload as the Refresh button does: tag
  scan, digest check, storing the result, version auto-upgrade and digest
  auto-upgrade. The rules of those features apply unchanged.
- R5.2 Override polls run one at a time, the most overdue first. The next poll
  of a workload is due one interval after its previous override poll
  **finished**, so a slow scan never overlaps the next one.
- R5.3 No override poll starts while a full scan runs. A poll that falls due
  meanwhile starts on the first tick after the full scan ends.
- R5.4 A failed override poll (the workload is not in the cluster, the cluster
  or the database cannot be reached, or the scan panics) is logged and stored
  as the override's last error. It never stops the poller, and the poll is
  tried again one interval later. A successful poll clears the last error.
- R5.5 A registry error during the tag scan is not a failed poll: it is stored
  on the workload and shown on the card, as with Refresh.
- R5.6 An override is kept when its workload disappears from the cluster, until
  it expires or is removed.

## R6 Notify without repeating

- R6.1 An override poll sends the "Update Available" notification for its
  workload only when the update is new compared with the workload's previous
  stored scan: nothing was stored before, the previous scan had no update
  available, or it had a different latest version.
- R6.2 The digest change notification and the commit notification are sent as
  today. Each is already sent once per change or per commit.
- R6.3 Full scans, the Refresh button and the ntfy re-scan notify exactly as
  today.

## R7 Global switch

- R7.1 `system.poll_overrides_enabled` (default `true`) turns polling
  overrides on or off for the whole instance.
- R7.2 When it is `false`, no override poll runs, stored overrides are kept
  until they expire, and setting or changing an override is refused with
  HTTP 409 and a message naming the setting. Listing and removing overrides
  still work.
- R7.3 The poller reads the switch on every tick, so a change to the config
  file applies without a restart.

## R8 API

- R8.1 `GET /api/poll-overrides` returns the switch, the allowed ranges, the
  default expiry and every override that has not expired.
- R8.2 `PUT /api/poll-overrides/{namespace}/{name}` with
  `{"interval_minutes": N, "expires_in_hours": H}` creates or changes an
  override and returns it. `"expires_in_hours": null` means no expiry. Without
  the field the expiry is 12 hours.
- R8.3 `DELETE /api/poll-overrides/{namespace}/{name}` removes an override and
  answers HTTP 204, whether or not one existed.
- R8.4 Invalid input is refused with HTTP 400 and an `{"error": …}` body: a
  namespace or name that is not a Kubernetes name, a body that is not JSON, an
  interval that is not a whole number from 1 to 1440, or an expiry that is not
  `null` or a whole number from 1 to 720. An unknown workload gives HTTP 404. A
  database failure gives HTTP 500.
- R8.5 The API has no login, like the rest of SlackWatch's API.
- R8.6 The CORS settings do not change. The web UI is served from the same
  origin and does not need them.

## R9 Show it

- R9.1 Each workload card shows its polling: "default schedule", or the
  override's interval, when it expires (or that it has no expiry), the time of
  its last override poll and its last error.
- R9.2 From the card the user can set an override with its interval and
  expiry, change both, and remove it ("Use default schedule"). Each action
  updates the card without a page reload.
- R9.3 A new override starts with 5 minutes and 12 hours selected. Changing an
  override starts with its interval selected, and with "No expiry" when it has
  none, or 12 hours otherwise; the editor says the expiry counts from saving.
- R9.4 An invalid custom value is reported on the card and not sent. An API
  error is shown on the card.
- R9.5 When the switch is off, the card offers no way to set or change an
  override, marks an existing one as paused, and still offers removal.
- R9.6 When the overrides cannot be loaded, the cards render as they do today,
  without the polling controls.

## R10 Keep stored workloads correct

- R10.1 `GET /api/workloads` returns the newest stored scan of each workload
  key, ordered by namespace and then name. Today the list keys the "newest
  scan" by workload name only, so a single-workload scan of `ns-a/app` hides
  `ns-b/app` until the next full scan. Override polls would make that
  permanent.
- R10.2 `return_workload`, used by the ntfy Upgrade callback, returns the
  newest stored scan of the workload. Today it has no `ORDER BY` and in
  practice returns the oldest.

## R11 Document it

- R11.1 A new page, `docs/workload_polling.md`, listed in `docs/SUMMARY.md`,
  describes the feature, its expiry, its timing, its notifications, the API and
  the operational notes below.
- R11.2 `docs/configuration.md` describes `poll_overrides_enabled`.
- R11.3 `README.md` mentions the feature.

## Not in this spec

- A reminder before an override expires, or a notification when it does.
- Setting an override with a pod annotation.
- Polling less often than the default schedule, or leaving a workload out of
  full scans.
- A cron expression per workload.
- Refreshing the page by itself to show new override poll results. The card
  shows what was stored when the page loaded or last changed.
- Pruning the scan history in the `workloads` table.
- Listing only one namespace's pods for an override poll.

## Operational notes

These go into `docs/workload_polling.md` (task 9). Nothing here needs action
from the owner.

- Anyone who can reach the UI can set overrides, down to 1 minute, on every
  workload. `system.poll_overrides_enabled = false` stops them all.
- Each override poll stores a row in `workloads`. A 1-minute override adds 60
  rows an hour, so 720 rows over the default 12 hours.
- Each override poll lists every pod in the cluster, as the Refresh button
  does.
- A failing auto-upgrade is retried on every override poll, so a broken GitOps
  setup is cloned once per interval until the override ends.
- Registry rate limits still apply. Tag listing and digest lookups use the
  adaptive pacing of the full scan, and a poll never starts while a full scan
  runs.
- A workload with `slackwatch.digest: "upgrade"` and a short override is the
  fastest dev loop SlackWatch offers: a rebuilt `:dev` tag is pinned and
  committed on the first poll after the push.
- `CLAUDE.md` already describes this feature (added with the spec), so no
  task edits it.
