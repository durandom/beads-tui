# btui on Vega

This fork of [Andreas Dellrud's btui v0.5.0](https://github.com/AndreasDellrud/beads-tui/tree/28e03140d32deb9363da05ef4bd11640fd15ea99)
keeps the [MIT notice](../LICENSE). It browses one checkout at a time. Vega owns
database access and the UAC starts agents. Browsing Ready grants no permission
to start work.

## Build and run

Use Rust 1.88 or newer and the fork's lockfile. In a checkout of
`github.com/durandom/beads-tui`, run the following commands.

```sh
nice cargo build --locked
nice cargo test --locked
nice cargo install --path . --locked --root "$HOME/.local"
```

The install step builds a release binary in `~/.local/bin`. For a smoke test
without installation, use the absolute path to `target/debug/btui` instead.
Upstream release archives lack this fork's Vega route.

In a human shell with `vega`, its bd plugin and the original `bd` on PATH,
change to a provisioned project checkout. Check its registration and try the
same read btui uses before opening the browser.

```sh
vega bd status
vega bd run -- -C "$PWD" --readonly list --json --limit 0 --status open,in_progress,blocked --sort priority
BTUI_BD=vega btui
```

To keep that route for subsequent sessions, export `BTUI_BD=vega` in the
human shell profile. The header shows **Vega · polling only**. A missing
marker is reason to check the executable and environment. Restart to change
`BTUI_BD`.

## Switch projects

On the Vega route, btui opens the registered project for the starting
directory. Linked worktrees match by Git common directory. Starting outside
a registered project opens the picker.

1. Press `p` or click **p projects** in the list or issue header.
2. Use the up and down arrows, `j` and `k`, or the wheel to select a row.
   Press Enter or click a row to open it. Home and End reach the first and
   last projects.
3. Press Escape to return to the current project, `r` to reload the registry
   or `q` to quit. Close other panels or finish typing a search before using
   the keyboard shortcut.

The picker shows each project's registered checkout and health. You can
select an unhealthy row. If access fails, the error stays visible and
`p` still works. A failed or empty registry leaves the picker available
for a retry.

Only the active checkout gets issue reads. Returning restores the list
view, sort, search, server filters and selected ID if still visible.
Selection is separate for each project and checkout and lasts until exit.
Opening a project always reloads data. Old details, history, cached issues
and late replies cannot populate the new view.

The picker runs `vega bd status --json` in a worker on open and reload.
It reads schema 1 or 2. Vega itself may probe registered clients for health.
The direct bd route has no registry or project picker.

## Work

On the project owner's host, start `BTUI_BD=vega btui`. From the browser
press `w` or click **w Work**. The project card stays above the list.
The header shows the time since the last good Work read. The card's
edit age only changes with time or a new edit.

| Key | Action |
| --- | --- |
| `1` / `2` / `3` / `4` | Show Decisions, Ready, Active or Held in the owner's order. Tab cycles through them. |
| Arrows, wheel, `j` / `k` | Select a ticket or scroll. Home and End reach the first and last list rows. |
| `v` | Expand the card to read long text, the tracker ID, mode and dispatcher times. |
| Enter | Open the selected Work ticket with intent, source, reasons, blockers, owner, branch and gate facts. Missing facts stay unknown. |
| `b` | Open that bead if it is in the browser's loaded list. Use `d` there to answer a decision. |
| `r` | Refresh the current Work read. |
| Esc | Cancel a preview or go back one screen. Return to the browser or bead before switching projects with `p`. |

For an epic or blocked bead outside the four lists, open it in the ordinary
browser (including via a relationship) and press `w` on its detail screen.
This opens its Work ticket directly.

### Go, Hold and Clear

Only the Slayer steers. On a steerable ticket, press `g` for Go, `h` for Hold
or `c` for Clear. Go allows eligible work to be selected. Hold blocks starts
and landing. Clear removes the target's steering labels. Check especially
which Go actions would become effective again.

Read the label changes, affected children, exclusions, blockers and running
workers. Scroll to the end of long previews. Press `y` to confirm that
preview or Escape to cancel. A changed revision or child set brings up a
new preview and requires a new confirmation. For a pending or uncertain
result, `r` only refreshes. An explicit `y` retries the same ID and may
complete the write. A conflict requires a new preview.

Work calls `vega api call steering.get` on the local vegad socket on open
and every 15 seconds while visible. It refreshes the ticket after confirmation.
The owner checks its claim, checkout and Beads health. Controls require
a matching owner in Vega's `steering.toml`, an eligible ticket and a human
session. Trackers and decisions cannot be steered. A failed read disables
controls immediately. After 30 seconds without a good read the view is
marked stale. Check the owner configuration and vegad, then press `r`.

All steering goes through `steering.preview` and `steering.apply` on that
socket. The owner journals the preview and verifies the result. btui never
sets steering labels with bd, starts a daemon or contacts another host.
The socket trusts local callers. Agents must never call `steering.apply`
or change `steer:*` labels.

## Write from a bead

In a human Vega session, press Enter to open a bead. The second header
line shows its actions. Direct bd and agent sessions stay read-only.
Any nonempty Vega shim marker (`CLAUDECODE`, `CODEX_THREAD_ID`,
`PI_CODING_AGENT` or `AI_AGENT`) disables edits, even when inherited.

| Key | Action |
| --- | --- |
| `c` | Add a comment under the usual bd identity. |
| `d` | Answer an open `slayer-decision` as Slayer. This replaces `c` on those beads. |
| `+` / `-` | Add or remove one ordinary label by name. |

Trackers marked `uac-tracker` are read-only. Label names may contain
letters, digits and `-_.:/` and cannot start with a dash. The editor
reserves `steer:*`, `uac-tracker` and `slayer-decision`.

Type or paste one line (up to 8192 UTF-8 bytes). Press Enter to review
the project, checkout, bead, action and trimmed text. Use the arrows to
read a long preview to the end. Backspace returns to editing, Escape
cancels and `y` sends once. Keep secrets out of the text. It travels in
command arguments and becomes part of the bead.

- Comments and labels use `vega bd run -- -C <checkout>`. Answers use
  `vega uac answer <id> <text>` in that checkout so Vega handles the
  review hint and UAC notification. **Saved** verifies the bead change.
  It cannot confirm delivery to a UAC.
- btui checks the preview against a fresh bead before sending. If the
  bead changed, review it again. The check and write are separate calls,
  so another writer can still race them.
- btui rereads the bead after sending. Each call has a 30-second limit.
  A timeout, unclear receipt or failed verification shows **Write uncertain**.
  Press `r` to check again. It only reads. If the read fails, keep checking
  or quit with `q` and inspect the bead after reconnecting. Otherwise press
  Escape to return. Check for late changes before starting a new edit.
  btui never resends automatically.

## Routing and refresh

- Unset `BTUI_BD` or `BTUI_BD=bd` uses upstream direct `bd` on PATH, including
  its optional event follower. Other values besides `bd` and `vega` fail at startup.
- `BTUI_BD=vega` passes the active checkout as one argument to
  `vega bd run -- -C <checkout> --readonly …` for every issue read, including the
  version probe, background reads and relationship previews. No command string
  is evaluated. A failed Vega read never retries direct bd.
- Before cutover, Vega uses the checkout's replicated database. After a
  coordinated cutover, the same command uses Vega's central client. Vega owns
  configuration, grants and credentials. btui cannot select a server, attach
  the checkout or start replication. Restart the browser after the switch.
- Vega's central client buffers results and limits project commands to 30 s.
  Both Vega modes therefore skip `events tail --follow`. btui polls `vc status`
  every two seconds and reconciles every 30 seconds. Press `r` for a manual
  refresh. A failed refresh may leave the last good view on screen. Check
  the error, run `vega bd status` and ask the UAC about missing access.
  btui also treats stderr diagnostics as errors even on exit 0. Check the
  project's Git `beads.role` setting with its owner if bd warns about it.

## What works

With bd 1.3.4 on both routes through Vega, `1`, `2` and `3` use active,
ready and closed lists. Click to select, scroll the wheel over a pane, and
press Enter for details with comments and relationships. Use `t` for the
dependency tree, `y` for the readiness explanation and `/` for local search.
Escape returns. These paths were checked with a replicated project and a
disposable central attachment in private PTYs.

In 1.3.4, `versions` and `blocked --flags` are unavailable. The history
and server filter panels explain the 1.4 requirement. Readiness uses
`ready --limit 0` on 1.3.4. Absence from that list alone leaves readiness
unknown. No 1.4 server was tested for this fork.

## Upstream options and maintenance

The fork defaults to no release checks and no agent discovery, selection
or worktree launch. The `u` overlay shows the disabled state. Only direct
mode accepts `BTUI_UPDATE_CHECK=1` for upstream stable release notices or
`BTUI_LAUNCHER=1` for the upstream agent controls. The Vega route ignores
both opt-ins. The upstream implementations remain in place for easier merges.

For the fork maintainer, start a review branch from the fork's main branch.
Fetch the `upstream` remote, verify the intended tag and merge that tag into
the review branch. Preserve the license and inspect new command sites in
`src/bd.rs` and `src/bd/`, event handling, updater and launcher defaults,
and footer hit testing. Run `nice ./scripts/validate`, the locked build and
tests above, and `git diff --check`. Repeat the PTY checks in both storage
modes, including a refused read with no fallback. Have the UAC land the
reviewed branch and rebuild from the fork.
