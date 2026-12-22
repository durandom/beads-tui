> **Vega fork** · [Build and configure the fork](docs/vega.md) and run
> `BTUI_BD=vega btui`. Press `p` or click **p projects** to [switch checkouts](docs/vega.md#switch-projects).
> Press `w` for [Work](docs/vega.md#work) on the project owner's host.
> Open a bead with Enter to [comment, change labels or answer a decision](docs/vega.md#write-from-a-bead)
> in a human Vega session. Direct bd stays read-only.
> The release badges, archives
> and launcher examples below refer to upstream. Agent launches and update
> checks default off and stay off on the Vega route.

<div align="center">

# btui

### Browse Beads at speed.

A fast, human-friendly terminal interface for exploring [Beads](https://github.com/gastownhall/beads) issues and turning ready work into isolated agent sessions.

[![Release](https://img.shields.io/github/v/release/AndreasDellrud/beads-tui?style=flat-square&color=a6e3a1)](https://github.com/AndreasDellrud/beads-tui/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/AndreasDellrud/beads-tui/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/AndreasDellrud/beads-tui/actions/workflows/ci.yml)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-fab387?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![MIT](https://img.shields.io/badge/license-MIT-89b4fa?style=flat-square)](LICENSE)

<img src="docs/assets/btui-preview.svg" alt="btui browsing a selected Beads task with issue details and agent controls" width="100%">

</div>

## Why btui?

| | |
|---|---|
| **Instant browsing** | Navigate pre-rendered issue summaries without waiting for `bd show` on every selection. |
| **Complete context** | Open descriptions, acceptance criteria, comments, dependencies, and dependents in a dedicated issue screen. |
| **Agent-ready work** | Press `w` to start the selected bead with Codex or Claude Code using Beads as the canonical task source. |
| **Safe isolation** | Inside [Herdr](https://herdr.dev), every managed session gets its own branch-backed Git worktree. |

`btui` stays deliberately small: it invokes the installed `bd` CLI with `--readonly`, consumes supported JSON output, and never becomes a second task database.

## Install

For Vega, use the [fork install instructions](docs/vega.md#build-and-run). The following methods install upstream.

### Prebuilt Linux binary

Download the archive and checksum for the current version from [GitHub Releases](https://github.com/AndreasDellrud/beads-tui/releases/latest), then:

```bash
sha256sum --check btui-*.tar.gz.sha256
tar -xzf btui-*.tar.gz
install -Dm755 btui-*/btui ~/.local/bin/btui
```

### From source

Requires Rust 1.88 or newer:

```bash
git clone https://github.com/AndreasDellrud/beads-tui.git
cd beads-tui
cargo install --path . --locked
```

## Quick start

Run `btui` from any directory where `bd` can discover a Beads workspace:

```bash
cd your-beads-project
btui
```

You only need `bd` on `PATH` to browse. Starting work sessions additionally requires at least one supported agent executable:

- [Codex](https://developers.openai.com/codex/cli/) via `codex`
- [Claude Code](https://docs.anthropic.com/en/docs/claude-code/overview) via `claude`
- optionally, [Herdr](https://herdr.dev) for isolated managed worktrees

## Controls

| Key | Action |
|---|---|
| `↑` / `↓`, `j` / `k` | Navigate issues or scroll the current detail view |
| `Enter` | Open an issue or follow the selected relationship |
| `Tab` / `Shift-Tab` | Select relationships in the issue screen |
| `1` / `2` / `3` | Show active, ready, or closed issues |
| `s` | Cycle priority, updated, and created sorting |
| `/` / `x` | Search loaded rows / clear local search |
| `f` | Edit Beads list filters |
| `y` | Ask Beads why the selected issue is ready or blocked |
| `t` | Browse the dependency tree with `←` and `→` to collapse and expand |
| `h` | Inspect recorded revisions. Press Space to mark a base, then Enter on another revision to compare |
| `w` / `W` | Start work / force a foreground agent session |
| `a` / `A` | Select the next / previous installed agent |
| `r` | Refresh in the background |
| `u` | Open update information (`r` rechecks there; `Esc` closes) |
| `Esc` / `Backspace` | Dismiss an error or return to the browser |
| `q` | Quit |

Click an issue or relationship to select it; double-click the same row to open it. Click a visible footer control to run its keyboard action (the agent control cycles forward). Blank space, borders, and clipped controls do nothing.

The mouse wheel scrolls the pane beneath the pointer. `Page Up` and `Page Down` move through longer previews and issue bodies without changing the selected issue.

In Why or the tree, press Enter to follow a link and Esc to return. Repeated tree
nodes marked `deduped` jump to their first occurrence. Use `<` and `>` to pan long
lines. History shows the metadata fields published by `bd versions`. Beads
1.4.0 reports snapshot size but omits the saved issue contents. Backspace
returns to the revision list. Browsing never turns recording on.

In the filter editor, type one value such as `status=open`, `state=closed`
or `id=proj-123` and press Enter to add it. Use arrows and Delete to remove
an entry, or `x` with an empty input to reset. Press Enter on empty input
to apply, or Esc to cancel. Values within a filter are alternatives.
`state` aliases `status`, so use one spelling throughout. Explicit statuses
replace the Active defaults. Closed fixes the status, and Ready rejects ID
filters. Local search still applies immediately to the resulting rows.

## From bead to work session

This upstream workflow requires direct mode and `BTUI_LAUNCHER=1` in the fork. Vega delegates launches to the UAC.

```text
select a ready bead ── w ──> validate eligibility ──> launch selected agent
                                                   ├─ Herdr: isolated worktree
                                                   └─ terminal: foreground handoff
```

The agent receives the bead ID—not a copied task description—and is instructed to:

1. Read `AGENTS.md` and repository instructions.
2. Retrieve the canonical task, dependencies, comments, and acceptance criteria from Beads.
3. Stop if the task is blocked; otherwise claim it and create a focused branch.
4. Implement, validate, and update Beads as appropriate.

Closed, blocked, and deferred beads are rejected before launch. A separate
`!` marks dependency blocking even for an open issue. A `?` means eligibility
is unknown and launch is unavailable. On older releases only explicit
membership in the full ready list can satisfy the dependency check. Foreground sessions temporarily release the terminal and restore `btui` when the agent exits. Herdr sessions preserve live login, trust, confirmation, timeout, and focus failures for inspection instead of silently deleting useful state.

The active agent is visible in the footer and saved to `$XDG_CONFIG_HOME/btui/config.toml`, falling back to `~/.config/btui/config.toml`. Executable detection does not imply authentication; first-run setup remains an explicit decision in the launched agent.

## Designed for responsive browsing

- Browser previews render directly from `bd list` data.
- Extended issue details load in the background and are cached by identity and freshness.
- Nearby relationships warm concurrently so following one often feels immediate.
- Independent, bounded viewports keep long lists and issue bodies under control.
- Wide terminals use side-by-side panes and narrow terminals stack them automatically.

## Beads compatibility

Browsing requires a working `bd` CLI and a workspace it can read.
Linux x86-64 embedded tests passed with **1.2.2, 1.3.0, 1.3.4 and 1.4.0**
in separate fresh stores. Those versions also passed against standalone Dolt
2.6.0. **Proxied-server browsing is unavailable** on these pins. The backend
is absent in 1.2.2 and later tested versions refuse strict read-only access.
Ask the owner for a supported workspace. See the [support matrix, source comparison and PTY measurements](docs/beads-compatibility.md).

**Beads 1.4.0 migration is irreversible.** A new binary can refuse even reads
against an older database. Leave the decision to the workspace owner. Back up
with the matching old tools and coordinate every client before upgrading.
Never run an older bd on a migrated store. Read the
[upstream upgrade notes](https://github.com/gastownhall/beads/releases/tag/v1.4.0).
btui never requests migration or bypasses a schema refusal.

### Optional faster notification

btui checks the revision every two seconds, requests a full refresh every
30 seconds and supports manual refresh with `r`. Unsupported or disabled
journals keep this polling path. Owners who want event notifications can run
`bd config set events-journal true` in a compatible workspace. Ensure every
writer, including agents and CI, records events. The journal is clone-local,
has no backfill and can miss syncs or other writes. btui never enables it.
A lost or pruned feed triggers reconciliation and retry. Events can save
unnecessary detail reads, but burst latency varies.

btui inherits your JSON output choice. Raw JSON and schema-1 envelopes are
supported. Explicit `BD_JSON_ENVELOPE` modes were [tested on 1.3.0](docs/beads-1.3-migration.md#json-envelope-qualification).
Unsupported schemas, malformed responses and truncated snapshots produce
visible errors while retaining the last good view. Failures preserve both
stdout and stderr diagnostics.

## Update checks

With direct mode and `BTUI_UPDATE_CHECK=1`, stable builds check the latest [GitHub release](https://github.com/AndreasDellrud/beads-tui/releases/latest) once at startup, in the background. A small notice appears when a newer stable version is available. Press `u` for versions, the release link, manual installation guidance, or check diagnostics. Inside the overlay, `r` rechecks after a 15-minute cooldown; arrows, page keys, and the mouse wheel scroll.

Set `BTUI_UPDATE_CHECK=0` before starting `btui` to disable all update requests. Prerelease and build-metadata versions also disable checks automatically. There are no periodic checks or persistent cache, and `btui` never downloads or installs updates. See [update behavior and manual instructions](docs/updates.md) for network limits and installation paths.

## Project boundaries

`btui` does not create, edit, claim, close, or synchronize Beads issues itself. Any mutation happens later inside the visible agent session. It does not read Dolt internals or `.beads/issues.jsonl`.

The installed `bd` executable and its JSON output are authoritative. Agent process control stays behind an executor-neutral task-to-session boundary so additional adapters can be added without rewriting selection or lifecycle policy.

## Development

```bash
./scripts/validate
```

The validation script runs formatting checks, Clippy with warnings denied, and the test suite. GitHub Actions runs the same boundary on pushes and pull requests. Release construction and publication are documented in [docs/releasing.md](docs/releasing.md).

For deeper context, see the [product boundaries](docs/product.md), [architecture](docs/architecture.md), and [project knowledge index](docs/index.md). Live work is tracked only in Beads (`bd ready`, `bd list`).

## License

[MIT](LICENSE) © Andreas Dellrud
