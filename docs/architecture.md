# Architecture

## Vega project lifetime

On the [Vega route](vega.md#switch-projects), `app::projects::Browser` owns
the active `App`. A separate picker worker reads the Vega registry and
resolves the starting Git common directory. Each visit creates its own
`CliSource`, optional readers, loaders and reply channels bound to the
registered checkout. Dropping the app cancels Vega reads and discards
the channels. Only a navigation bookmark keyed by project and checkout
survives. The process working directory stays unchanged.

For [human edits](vega.md#write-from-a-bead), `app::edit` holds a snapshot
and captures all input through confirmation and verification. A worker
in `bd::write` checks the snapshot, rechecks permissions, sends at most
one Vega command and reads the result back. A verification retry skips
the send. The editor keeps the active project fixed during this sequence.

[Work](vega.md#work) lives in `app::steering`. One view owns the selected
location, its last successful read time, a single worker reply channel
and any preview. Opening a ticket uses a fresh `TicketV1` read by ID.
`bd::steering` calls the local Vega API, checks response identity and schema,
and rejects agent actions at the command boundary. `ui::steering` renders
the server lists without reclassifying tickets. Only the owner computes
effective intent, journals changes and checks revisions.

## Current implementation

`btui` is a single Rust process with six small boundaries:

1. `src/bd.rs` invokes `bd --readonly` directly by default or via the [Vega route](vega.md#routing-and-refresh), without a shell, and deserializes JSON from `bd list` and `bd show`. Its narrow command-runner seam keeps process outcomes deterministic in tests without changing the production API. Direct mode also supervises an optional readonly `bd events tail --follow --json` child with bounded record/diagnostic readers, coalesced invalidation, 30-second retry backoff, and explicit child reaping. Older binaries and disabled journals retain polling without an event error.
2. `src/app.rs` owns views, sorting, semantic selection, independent bounded viewport offsets, filtering, background refresh, speculative relationship cache warming, transient success feedback, and persistent dismissible error state. A dedicated standard-library worker translates active/ready/closed views and priority/updated/created sorting into `bd list` options; generation IDs prevent superseded refresh results from replacing newer state. A second worker checks the supported `bd vc status --json` revision every two seconds and requests a quiet list refresh only when that revision changes. Detection failures are visible, retried, and do not disable manual refresh. Events request coalesced list reads and invalidate affected enrichment. A 30-second reconciliation timer covers changes outside the journal or revision signal. Refresh marks detail dirty and invalidates speculative reads even when timestamps are unchanged. Selection renders immediately from the list record and retains its issue identity across refreshes where possible. A separate two-worker queue runs speculative `bd show` requests so the selected relationship and its nearest neighbors warm concurrently without delaying authoritative list or foreground detail work. IDs are deduplicated, a newly visible issue replaces obsolete pending work, and changing relationship selection reprioritizes that target.
3. `src/ui.rs` renders that state with Ratatui. It uses side-by-side panes in wide terminals and stacked panes in narrow terminals, calculates content-aware scroll bounds after wrapping, and maps mouse coordinates to the pane under the pointer. Wheel scrolling therefore moves a viewport without changing issue or relationship selection. The existing two-row footer is divided into a status row and a permanently visible keybinding row, so activity and errors never displace interaction help or change content height.
4. With the direct-mode launcher opt-in, `src/agent.rs` owns the supported executor registry and selected default. It detects executable Codex and Claude Code installations on `PATH` in stable order, restores the selected stable ID from the XDG configuration directory, and atomically persists shifts. Missing, malformed, and unavailable selections fall back without introducing an Omarchy or Herdr preference dependency.
5. With that same opt-in, `src/work.rs` translates one selected issue into an executor-neutral work request. It rejects closed, blocked, and deferred issues, constructs a canonical ID-only prompt and sanitized branch name, and launches processes directly without a shell. Outside Herdr it starts the selected executable with the repository as its working directory and hands over the foreground terminal. Inside a complete `HERDR_ENV` context it creates a labeled branch-backed worktree workspace, starts a uniquely named agent using the selected Herdr kind, submits the same prompt, and focuses it. The linked worktree isolates the agent's branch from the checkout running `btui`. Prompt submission asks Herdr to observe initial activity: a five-second timeout is accepted only when the agent is demonstrably working, while an idle login/setup screen remains a visible preserved-session error. When Herdr detects a hook-trust or other startup confirmation screen, the launcher preserves and focuses that agent, waits up to five minutes for it to become ready, and then submits the original prompt without bypassing trust. Only failures before a matching agent exists remove the newly created worktree; timeout, cancellation, and later failures preserve the live session for inspection. A final focus failure also preserves the agent and becomes a visible warning. `Shift-W` provides an explicit foreground retry.

6. `src/update.rs` owns stable-release metadata, semantic version comparison, request limits, and the volatile checker state. With the direct-mode update opt-in on a stable build, `App::load` starts one request and `App::poll` consumes results without waiting. `App` owns overlay visibility and scroll state, `src/main.rs` captures overlay input, and `src/ui.rs` renders the notice and scrollable information panel. Update failures stay separate from Beads and launch errors. There is no installer or persisted update state. See [updates](updates.md) for policy and manual guidance.

Each managed startup runs on its own standard-library worker in `src/work.rs`.
`App` polls every pending result without waiting and tracks launches by task ID.
Different tasks may start concurrently; a task already starting cannot be launched
again, even with a different executor. Pending feedback identifies one launch or
lists the active task IDs. Completions are independent and refresh Beads after
success. Warnings, failures and unexpectedly disconnected workers identify their
task and are queued individually; Escape dismisses one outcome and exposes the
next, with the remaining error count shown in the footer. Another task's success
or a new launch does not clear unseen errors. Navigation,
filtering, refresh and redraw continue during startup and confirmation waits.
Foreground handoff and normal quit wait until all managed startups return so the
process cannot abandon partial worktrees or prompt delivery. Foreground agents
still take over the current terminal synchronously.

The process inherits its working directory so Beads and launched agents resolve the same workspace a direct command would. It owns no issue persistence and calls no mutating `bd` command. Final confirmation of readiness, claiming, implementation, and closure belong to the visible agent session after it has successfully launched. Foreground agents create their own branch; Herdr creates the branch atomically with the isolated worktree before starting the agent.

```text
keyboard -> application state -> Ratatui frame
                    |
                    +-> bd --readonly list/show --json -> typed issue data
                    |
                    +-> selected issue ID + active executor -> work request -> foreground or Herdr
```

## Authority and compatibility

The installed `bd` executable and its JSON output are authoritative. The typed representation deliberately defaults optional display fields so additions and omitted optional values remain compatible; missing identity, title, status, priority, or type is treated as malformed output.

`src/bd.rs` normalizes raw payloads and schema-1 envelopes before typed parsing
for list, enriched show, and revision status. An envelope requires both
`schema_version` and `data`; a legacy object with a `data` field alone is not
unwrapped. Explicit schema versions must be the integer 1. Optional pagination
metadata stays alongside the untouched payload; malformed metadata and truncated
snapshots are rejected rather than replacing an unlimited list with partial data.
Unknown optional payload fields remain compatible. Parser context reaches the
UI, whose existing generation checks and error path retain the last good state.

Nonzero exits preserve both stdout and stderr verbatim, including structured
`error`, optional `code`/`hint`, and plain diagnostics. An unexpected nonempty
stderr on success also becomes a visible error. The legacy JSON deprecation
notice is terminal-only in pinned 1.3.0 and does not occur on captured command
pipes, so no blanket stderr suppression or environment override is needed.

Event records remain JSONL. Initial truncation can be a pretty-printed schema-1
envelope; mid-follow truncation remains a raw one-line error in 1.3.0. Both reach
the existing rebaseline path. Structured stderr documents are accumulated within
an 8 KiB bound so pretty-printing does not discard code or remediation fields;
unknown diagnostics cause visible polling fallback. The disabled-journal and
unsupported-command notices retain their established fallback behavior.
The [tested JSON matrix](beads-1.3-migration.md#json-envelope-qualification)
qualifies released binaries, not a future v2.0 implementation.

### Event consistency

The [pinned CLI matrix](beads-compatibility.md) qualifies the default JSON
contracts through 1.4.0. The CLI has no bounded way to bracket a list with two
journal heads. A typed projection therefore drives cache invalidation only.
Every list comes from bd, including ready membership, sort ties and counts.
An omitted journal `is_blocked` defaults to false. It never grants launch
eligibility. A single unblocked update or comment evicts that ID and cached
issues referencing it. Graph operations, blocked projections, mixed identities,
deletions and uncertain coverage clear the cache. Navigation supersedes old shows.
While a show runs, btui remembers up to 1,024 distinct targeted IDs and
checks newly discovered relationships before caching the result. A match,
overflow, mixed batch or revision change marks the response dirty. The
open issue can display that response while writes continue. It cannot
authorize work, populate the cache or overwrite browser status. Following
a relationship from that response uses only the target ID. A successful
list triggers another show once the current one finishes. Failed foreground
reads, including the first show, retry on the next successful list refresh.
A successful list also retires pending speculative reads and drops cached
details missing from the list or carrying a different timestamp. Following
a dropped relationship therefore requires a fresh show. A failed show
evicts its own entry. Reopening another valid cache entry clears the old
detail retry state.

The monitor distinguishes sequence validation, UI delivery, list dispatch and
acknowledgement. A successful current-generation list acknowledges only the
batch delivered before dispatch. Later notifications schedule one follow-up.
An authoritative response can still render during sustained writes. Historical
events never supply display values. Interrupted streams retry from the accepted
cursor. Malformed input and unexplained gaps reset it. Truncation holds the
reported head pending successful reconciliation, even across a slow or failed
list. No cursor persists across processes or foreground handoffs. Periodic
reads cover silent gaps. The monitor cannot prove a live store's identity.

Both bd and direct executor subprocesses drop inherited `BD_ALLOW_MIGRATE`,
`BD_ALLOW_REMOTE_MIGRATE` and `BD_IGNORE_SCHEMA_SKEW`. No workspace setting
is changed. An independently running session manager can have its own
environment. The prompt requires the executor to stop on schema or claim
refusal. Operators remain responsible for their other writers.

Browser preview fields come directly from the authoritative list snapshot, so navigation never pays for redundant `bd show` processes. Opening the dedicated issue screen requests comments and dependents through the generation-guarded primary worker, caches the enriched issue by identity and freshness, and ignores results after the user returns to the browser or follows another relationship. Once relationships are known, their extended representations warm into that same cache in selection-proximity order without replacing the visible issue. A failed speculative request stays silent and normal foreground navigation remains the retry path. Warming is deliberately scoped to relationships rather than unrelated repository history.

The event child is stopped and reaped before foreground agent handoff and restarted
with a fresh refresh on return, including launch failure. It is also reaped when
the app exits. No journal is enabled automatically; every writer must be configured
by the workspace owner. An empty stream is not treated as proof of completeness.
Unknown records, malformed or oversized JSON, stream death and unexpected stderr
leave the last good view available with a visible error on either screen while
periodic and manual refresh continue. Direct row replay stays disabled under the
[snapshot consistency gate](beads-1.3-migration.md#stream-snapshot-and-cache-consistency).

## Validation boundary

Unit tests cover representative extended JSON fixtures, exact view/sort/show/revision command construction, process failures, JSON adaptation, non-blocking delayed loads, zero-show browser navigation, revision-triggered refresh, unchanged-revision suppression, transient monitor recovery, refresh and detail generations, relationship warming order, deduplication and concurrency bounds, cached screen reopening, related-Bead navigation, selection retention, bounded pane scrolling, pointer-to-pane routing in wide and narrow layouts, multi-field filtering, recoverable worker errors, executor detection/configuration/cycling, work eligibility and prompt authority, Codex and Claude foreground command construction, terminal restoration, Herdr kind selection and JSON adaptation, hook-confirmation recovery, partial-launch cleanup, bounded names, and recoverable timeout/exit/focus failures. `cargo clippy` and `cargo fmt` protect the Rust boundary. The separate [PTY harness](../scripts/qualify-pty) tests a controlling terminal with synthetic workspaces. Human visual acceptance is separate from both automated checks.

The browser header describes the last successful list. Requested view,
sort and server filters remain separate so a failed read can be retried
or edited. Opening and closing detail preserves the list error until a
successful list replaces the retained rows. A view incompatible with the
current filters opens the filter editor with the reason and leaves the view
unchanged. When detail changes a row's status, local search recomputes
membership before the user returns to the browser.

## Optional Beads reads

The two workers in `src/app/optional.rs` share a background
`bd --readonly version --json` probe. A successful version is cached for the session.
After a failed attempt each successful list permits one new shared probe,
including manual refresh and recovery. After a probe failure, detail refresh
requests a new list before retrying eligibility. Eligibility batches use a separate
queue from user-requested diagnostics. List, show, revision polling and
event fallback remain independent. Each optional request owns a reply
channel. Dropping it cancels obsolete queued and running commands. The
adapter drains stdin and both output streams concurrently, limits reads
to 30 seconds and reaps children on cancellation.

The [qualified releases](beads-compatibility.md) all support
`ready --explain` and `dep tree`. The tree uses depth 32, at most 500
displayed nodes and the CLI row limit from 1.3 onward. Beads 1.4 adds
policy-aware `blocked --flags`, repeated list filters and `versions`.
Backend refusals, disabled recording and read failures remain distinct.
Version history exposes [revision metadata](https://github.com/gastownhall/beads/blob/v1.4.0/internal/storage/version_lister.go).
Local revision numbers do not identify Dolt commits. The browser never
substitutes commit history or guesses missing snapshot contents. Comparisons
use raw metadata before escaping control characters and literal backslashes.

Each list request discards eligibility. Manual refresh, journal or revision
changes, changed list contents and failed list reads invalidate diagnostics
while keeping the editor draft and return path. Idle periodic checks keep
diagnostic snapshots and their navigation state when the list is unchanged.
Use `r` in a diagnostic to reload data outside the current list. The current visible IDs and any open linked issue
share a single newline-delimited flag batch. Missing flags stay unknown.
Older releases require positive membership in `ready --limit 0`. Why vetoes cached negative flags for every ID in the blocked
results until refresh, even if the requested ID is absent or ambiguous.
Why never authorizes work. Stored status remains a separate guard. Activating a cached
relationship reconciles browser status just like a fresh foreground show.
A cached launchable status conflicting with a browser or relationship
veto requires a fresh show. A selective list evicts cached details whose
status differs in either direction. Successful list and clean foreground
reads also update linked statuses in active, cached and saved parent views,
plus the saved parent's own status and timestamp. A clean foreground show
retires the previous prefetch generation before accepting new observations.
A new list status that differs from open detail
also requires a show, even when timestamps agree. A conflicting list marks
the current detail dirty immediately, so following a diagnostic link saves
only the parent ID until the replacement show finishes. Launch remains unavailable
until the read succeeds. Valid foreground, prefetch, relationship and
tree observations also record closed, deferred and blocked statuses by ID.
Tree observations include all returned entries before local row, depth
or cycle limits are applied. Upstream omissions remain unknown.
These can veto work even without opening the cached issue. A clean foreground
show for that ID or a full refresh can clear the veto. The adapter requires
named issue and flag fields and a single matching issue for show. The Ready browser
always uses `list --ready` and preserves Beads ordering.

Run `scripts/qualify-pty /absolute/btui /absolute/bd 1.4.0 off --features`
with the matching pinned version for an isolated embedded terminal check.
