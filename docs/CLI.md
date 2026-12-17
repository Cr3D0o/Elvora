# Elvora command line

Elvora keeps its SwiftUI application and adds one shared command surface for people, scripts and AI agents. `elvora` and the older `elvora-tool` use the same Swift services as the GUI. The CLI never replaces the window, never runs a game by itself, and never turns a screenshot into the source of truth.

## Install the command

The release app carries the CLI in `Elvora.app/Contents/Resources/cli`:

```text
Elvora.app/Contents/Resources/cli/elvora-cli   the actual binary
Elvora.app/Contents/Resources/cli/elvora-tool  the legacy binary
Elvora.app/Contents/Resources/cli/bin/elvora   wrapper that sets ELVORA_APP
Elvora.app/Contents/Resources/cli/bin/elvora-tool
```

Put the wrapper folder on `PATH`, or link the public names into a folder already on it:

```bash
ln -sf "/Applications/Elvora.app/Contents/Resources/cli/bin/elvora" ~/.local/bin/elvora
ln -sf "/Applications/Elvora.app/Contents/Resources/cli/bin/elvora-tool" ~/.local/bin/elvora-tool
```

From a source checkout, build the product and use its path, or copy it under the public name:

```bash
cd elvora-launcher
swift build -c release --product elvora-cli
mkdir -p ~/.local/bin
ln -sf "$PWD/.build/release/elvora-cli" ~/.local/bin/elvora
```

The product is named `elvora-cli` because macOS compares `Elvora` and `elvora` as the same path; the app's main executable must keep the name `Elvora`. The installed command is still `elvora`. A standalone CLI reports `app_version: "not_installed"` and `app_bundle: null`; it does not borrow the version of an unrelated `/Applications/Elvora.app`.

## First calls

```bash
elvora capabilities --json       # discover the whole supported surface
elvora status --summary --json   # small app/library/GUI summary; no library scan while the GUI is closed
elvora games list --json
elvora game info "PPSA00000" --json
elvora game test "PPSA00000" --json
elvora logs --level error --lines 100 --json
```

Every structured command accepts `--json`. The response has one envelope:

```json
{
  "success": true,
  "command": "games list",
  "data": {"games": [], "total": 0, "returned": 0},
  "error": null,
  "metadata": {"cli_version": "1.0.0", "schema_version": 1, "elapsed_ms": 12}
}
```

```json
{
  "success": false,
  "command": "game info",
  "data": null,
  "error": {"code": "GAME_NOT_FOUND", "message": "The requested game could not be found."},
  "metadata": {"cli_version": "1.0.0", "schema_version": 1}
}
```

JSON is compact, has sorted keys, contains no terminal colour codes, and is valid Foundation JSON. Dates are ISO-8601 strings. Large lists are bounded by `--limit` (and `--offset` where a list is pageable).

## Exit codes

| Code | Meaning |
|---:|---|
| 0 | success |
| 1 | general failure |
| 2 | invalid arguments |
| 3 | resource not found |
| 4 | operation unsupported |
| 5 | permission denied |
| 6 | compatibility failure |
| 7 | timeout |
| 8 | cancelled |
| 9 | internal error |
| 10 | application unavailable |
| 11 | operation still running |

`game test` and `compatibility check` return 6 when the report contains blockers even though their JSON `data` is the useful report. With no blockers they return 0, but the report is still `not_tested` with `compatible: false` and `tested: false`; exit 0 is not a compatibility claim. A launch request that Elvora accepts returns 0 with `launch_state: "request_accepted"`; it does not claim the game is running.

## GUI and headless operation

Library inspection, scanning, settings, logs, diagnostics, engine checks, backend operations and preflight run without the GUI. They use `ElvoraCore` directly and the same preference suite as the GUI (`org.elvora.launcher`, key `Elvora.preferences.v1`).

The following belong to the running application lifecycle and require the GUI control channel:

- `game launch`, `game stop`
- `processes list`, `processes inspect`
- `controller status`, `controller inspect`

Use `game launch <id> --start-app` to open Elvora and wait for the channel. The socket is a same-user Unix-domain socket at `~/Library/Application Support/Elvora/control.sock`; it is created with mode 0600 inside a 0700 folder. It is versioned, has a bounded frame size, and accepts only the closed action set `status`, `games`, `rescan`, `select`, `launch` and `stop`. It never executes a shell command.

## Shared state

- CLI settings changes write the shared preferences JSON and post a distributed notification; the running GUI reloads immediately.
- CLI library-folder changes use the same `LibraryFolders` rules and notification; the GUI rescans.
- GUI selection, running state, progress and controller state are read live through the control channel.
- Installation and scanning are the real `Installer`, `GameLibrary` and `LibraryWatch` services, not copies.

## Logs and diagnostics

Game logs remain in `~/Library/Logs/Elvora`, launcher health in `~/Library/Logs/Elvora/Launcher`, and macOS unified logging under `org.elvora.launcher`.

```bash
elvora logs --lines 200 --since 30m --json
elvora logs --level error --game PPSA00000 --json
elvora logs --follow
elvora logs search "unsupported instruction" --json
elvora diagnostics health --json
elvora diagnostics errors --json
elvora diagnostics crashes --json
elvora diagnostics collect --destination ~/Desktop
elvora diagnostics collect --output ~/Desktop/elvora-report
```

The bundle contains the application version, OS/architecture, redacted preferences, health, resources, per-game compatibility, service names, crash-file names and bounded log text. Credentials and the hostname are removed; game/volume paths are shortened to names, home-directory prefixes become `~`, and mounted volume names become `<volume>`. A launcher record that only shows the app ended without quitting is reported as unconfirmed, not as a crash. Nothing is uploaded.

## Installation and launches

`install` exposes only the real `Installer` pipeline: toolkit discovery, `Installer.plan`, `UnlockSpace.shortage`, `FreeSpace`, the existing conversion, backups and `.Elvora` layout. It never overwrites an existing installed copy silently. `--dry-run` shows the plan; `--yes` is required for the real run; `--background` starts the same install in a detached `elvora` worker and returns an operation ID, so another process can follow it with `operations status` or `operations wait`. `install` is the actual unlock operation; there is no second invented unlock implementation.

```bash
elvora install inspect "PPSA00000" --json
elvora install "PPSA00000" --dry-run --json
elvora install "PPSA00000" --yes
elvora operations list --json
elvora install status <operation-id> --json
```

Game execution is owned by `AppModel`: PlayStation titles use the ARCANE identity and existing relinker/MoltenVK play path. Xbox titles use VORTEX through the GUI's Play action, which starts the separate GPL VIctory process. `game launch` is the PlayStation launch request; it deliberately does not map an Xbox title onto the PS5 path. The CLI asks the running GUI to launch and reports the request and any observed starting/running state. `--background` returns after the GUI accepts the request without reading an observed state; launch is asynchronous either way. ARCANE is early-stage: a request accepted by the GUI is not a promise of a completed boot or a playable game.

Performance evidence is inspectable without inventing numbers:

```sh
elvora performance list --json
elvora performance compare checkout-default 16gb --json
elvora performance list --vx --json
elvora performance inspect <run-id> --json
elvora performance compare <before-run-id> <after-run-id> --vx --json
elvora performance export <run-id> --file /tmp/vortex-run.json
elvora performance play <title-id> --scene menu --seconds 60 --record --yes
elvora performance frames ~/Library/Logs/Elvora/Victory/run.log --warmup 5 --scene menu
elvora performance import ~/run.json --yes
```

`performance frames` reads the frame lines a finished VORTEX session log already carries and reports
nearest-rank p50/p95/p99/min/max, 1%-low, report-window CV, dropped draws and streaming counters;
it records nothing and refuses a log without a frame report. The percentiles are over the runtime's
five-second aggregate report windows, not individual frames. `--scene` records the scene explicitly
(unrecorded stays `unknown`, never gameplay). The JSON also carries the runtime's own `build`
marker as `runtime_log_build`; it is a frame-only report (`evidence_scope: frame-only`) because the
log has no cache snapshot or pipeline manifest, and its `limitations` list says so.

`--vx` reads the launcher's unified VORTEX evidence: the run's scene, cache state and manifest
fingerprint, frame/pipeline/system/startup counters, exact versions, enabled optimisation switches
and raw report windows. A two-run comparison reports both sides' duration and measured/raw window
counts, marks an under-sampled pair `underSampled` and `inconclusive`, and exits 1. `performance play --record` archives a clean bounded launch into that same
family; without it, the launch probe records nothing. `performance inspect` and `performance
export` write the same schema-1 `elvora.vx-performance-evidence` document, and `performance list
--vx` reports corrupt archive files instead of silently omitting them. A two-run comparison is descriptive, never claimable,
and exits 1 for a regression or an inconclusive pair. Full details are in
[`rank6-performance-evidence.md`](rank6-performance-evidence.md).

`performance import` copies a `PerformanceRun` JSON document into Application Support; the run's
own `source` and `provenance` fields are preserved. A comparison stays inconclusive unless both
profiles have three runs, 120 samples per run after warm-up, matching fingerprints, `realGTAVI`
sources and non-partial provenance.

The legacy `elvora-tool remote` pretend launches remain a simulation. They are reachable through `elvora test simulation` or the compatibility command `elvora-tool remote`; both print a simulation warning, and they are never reported as a game launch.

## Security

Commands are classified in `capabilities`: read-only, modifying, destructive, confirmation-required, GUI-required and asynchronous. The CLI:

- uses no shell interpolation for metadata, archive names or configuration;
- validates paths and confirms destructive writes;
- refuses to delete a game folder when removing a library entry;
- bounds JSON/log/list output and backend reads;
- keeps controller pairing credentials and session secrets out of CLI output;
- redacts credentials in configuration exports and privacy-reduces diagnostic bundles;
- never uploads a diagnostic report.

The control socket is local-only and same-user. Do not expose it through a network proxy.

## Legacy `elvora-tool`

The old single-purpose commands remain: `unwrap`, `scan`, `install <game-folder> <games-folder>`, `theme`, `toolkit-check`, `engines`, `update-check` and `remote`. New shared groups are also dispatched by `elvora-tool`, except `install`, where the old positional form is preserved; use `elvora install` for the game-ID form. Scripts that used the old commands keep working.

## Troubleshooting

`APPLICATION_UNAVAILABLE` means the GUI-owned action could not connect. Open Elvora or pass `--start-app` for a launch. `game status` still reports on-disk state while the GUI is closed.

`COMPATIBILITY_FAILURE` on `game test` means a critical preflight check failed; read `data.checks` for the exact item. A missing toolkit blocks installs, not launching an already-installed game.

`OPERATION_STILL_RUNNING` is exit 11: call `operations status <id>` or wait again with a longer `--timeout`. An operation owned by another CLI process is not cancelled by a second process; this is deliberate rather than pretending cancellation succeeded.
## VX warm, prebuild and repeated-launch guardrails

```bash
elvora performance record <title-id> --seconds 60 --yes --json
elvora performance warm <title-id> --limit 2000 --yes --json
elvora performance warm <title-id> --again --limit 2000 --yes --json
elvora performance prebuild <title-id> --timeout 600 --yes --json
```

`performance record` is the only command that creates a pipeline manifest; it requires a clean run
that exits 0. `performance warm` only consumes the exact manifest for the current cache identity and
performance mode. It never calls `translate`, and `performance prebuild` never warms the driver
cache. Both are bounded to two workers, one after a pressure event, and a 4,096 MB budget on 8 GB.
Both also require a Rank 7 VIctory runtime (`warm-ledger v2` / `prebuild-ledger v2`); a runtime
without those markers is refused instead of being allowed to report a legacy warm as successful.

The JSON result includes `succeeded`, `completed`, the runtime fingerprint, the selected/known/
skipped counts, made/bad/refused/crashed counts, current-fingerprint bad and foreign/malformed
ledger counts, driver identity, memory samples, and driver/host-library growth. A second identical
warm is successful with `made: 0`; an existing bad key is retried only when `--again` is passed.

`--timeout <seconds>` is enforced on the whole child process tree. A timed-out warm or prebuild
returns exit code **7** with error code `TIMEOUT`, `success:false`, and the partial result in
`data`; it does not silently promote a pending host library. A second heavy job while warm,
prebuild or Play is already running is refused with the shared lock path. Full details, cache
identity fields and the reproduced failure cases are in
[`vx-warmup-2026-12-07.md`](vx-warmup-2026-12-07.md).
