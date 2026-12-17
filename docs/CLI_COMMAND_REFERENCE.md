# Elvora command reference

All commands accept `--json`, `--quiet`, `--verbose`, `--no-color`, `--timeout <seconds>` and `--output <file>` unless noted. `--output` writes the JSON envelope (or human text) to a file, creates missing parent folders, and still writes with `--quiet`; parse and command errors also write the requested error envelope. `diagnostics collect --output <folder>` instead names the exact report folder, creating it when missing. `--limit`, `--offset`, `--since`, `--until`, `--filter`, `--pid`, `--operation` and `--error-code` apply where the command's schema lists them.

Run `elvora help <command>` for the same schema, or `elvora capabilities --json` for machine-readable arguments, effects, confirmation and GUI requirements.

## Discovery

| Command | Purpose |
|---|---|
| `elvora help [command]` | Human help. |
| `elvora commands` | Canonical command paths. |
| `elvora version` | CLI, schema and app version. |
| `elvora capabilities [--json]` | Every command, argument, option, output envelope, exit code, side effect and requirement. |
| `elvora inspect` | App bundle, preference file, logs, support, socket and service paths. |
| `elvora status [--summary\|--detailed]` | App/library/engine/toolkit summary, GUI connection and running game. With `--summary`, a connected GUI supplies the library counts; while the GUI is closed, `games`/`installed` are null and the library is not scanned. |
| `elvora health` | Checks backend, engine, toolkit, logging, library and control channel. |

## Games and library

### `games list`

```bash
elvora games list [--search <text>] [--limit <n>] [--offset <n>] [--installed] [--json]
```

Returns `games`, `total`, `returned`, `offset`, `limit` and `folders`. Each game includes stable `id`, `title_id`, `title`, `version`, `folder`, `executable`, `platform`, installation `state`, `installed`, `outdated`, `decoy`, add-on count, update version and artwork paths. Xbox metadata is included for Xbox titles. Missing values are null, never invented.

### `game info` / `game inspect`

```bash
elvora game info <game-id|title-id> --json
```

Looks up by the stable game ID (the folder path), the title ID when unambiguous, or an unambiguous title. Returns detailed metadata, installation record, add-ons and update detail.

### `game status`

```bash
elvora game status <game-id|title-id> --json
```

Uses the GUI's live game state when connected (`locked`, `queued`, `installing`, `installed`, `starting`, `running`, `stopping`, `xbox`, `failed`) and falls back to on-disk installation state while the GUI is closed. If the GUI is running but has not scanned the game yet, `gui_connected` stays true and `gui_game_absent` is true. Includes the owned PID and bounded `ps` data when running or starting.

### `game test`

```bash
elvora game test <game-id|title-id> --json
```

Read-only preflight: folder, `eboot.bin`, `sce_sys/param.json`, executable format, installation, toolkit availability, engine availability, free space and decoy state. Exit 6 when blocked. It does not launch the game or claim a startup milestone. `status` is `not_tested` when no critical static check fails and `unsupported` when one fails; `compatible` and `tested` are always false. The `runtime_execution` check is non-critical and reports that no runtime test was run. There is no `ready` success field.

`game test-runtime` is intentionally unsupported (exit 4): this build has no reliable verified game-start milestone. Use `game test`, `game launch`, then `game status`.

### Library directories

```bash
elvora library add-directory "/path/one" ["/path/two"] --yes
elvora library remove-directory "/path/one" --dry-run
elvora library remove-directory "/path/one" --yes
elvora library scan [--directory "/path"]
elvora library status
elvora library incomplete
```

`add-directory` validates every folder before writing, rejects non-folders and unreadable folders without partial changes, and de-duplicates using `LibraryFolders`. `remove-directory` only removes the library entry; it never deletes game files. `scan` uses `GameLibrary.survey`/`merge` and reports duplicates by title ID, incomplete dumps, folder connectivity and duration.

## Installation and unlocking

```bash
elvora install inspect <game-id> --json
elvora install <game-id> --dry-run --json
elvora install <game-id> --yes [--background] [--timeout <seconds>]
elvora install status <operation-id> --json
```

`install` and `unlock` are the same real operation. The CLI uses `Toolkit.locate`, `Installer.plan`, `FreeSpace.available`, `UnlockSpace.shortage` and `Installer.run`; it does not duplicate conversion logic. Dry-run returns the required and free space, output bundle and toolkit. A real install requires `--yes`; an existing current installation is refused with `ALREADY_INSTALLED`. With `--background`, the command returns immediately with an operation ID while a detached `elvora` worker runs the same install; follow it with `operations status <id>` or `operations wait <id>`. Failures retain the operation ID, the last reached stage, tool exit code, tool tail and `~/Library/Logs/Elvora/<titleID>-unlock.log` reference. Xbox and decoy builds are refused.

Operation records are stored in `~/Library/Application Support/Elvora/CLI/operations.json`, bounded to the latest 100. They are not a database. Progress updates only when the existing installer reports a stage/fraction.

## Launch, stop and processes

```bash
elvora game launch <game-id> [--start-app] [--background] --json
elvora game stop <game-id> --yes --json
elvora processes list --json
elvora processes inspect <pid> --json
```

Launch and stop belong to the live GUI. `game launch` requires an installed, non-Xbox, non-decoy game and returns `launch_state: "request_accepted"`, `observed_state` (`accepted`, `starting` or `running`), operation ID, engine version, timestamp and a PID only when the GUI already reports one. It never reports a startup screen or a completed boot. `--start-app` opens Elvora and waits for its channel, up to 25 seconds. `--background` returns immediately after acceptance with `observed_state: "request_accepted"` and does not read a PID. `game stop` cancels a game that is still starting, asks a running game to close, and requires `--yes`.

`processes` only reports processes Elvora owns; `processes inspect` refuses a PID that is not the live owned game. No arbitrary process termination is exposed.

## Operations

```bash
elvora operations list [--filter <status>] [--game <id>] [--limit <n>] [--offset <n>]
elvora operations status <operation-id>
elvora operations wait <operation-id> [--timeout <seconds>]
elvora operations cancel <operation-id> --yes
```

States are `running`, `accepted`, `completed`, `failed`, `cancelled`, `interrupted` and `cancel_requested`. A running operation whose owning CLI process disappeared is marked `interrupted` when inspected. Wait exits 11 while still running. Cancellation is supported only for a launch that is now the owned running game; install cancellation from a second CLI process is refused because it cannot safely reach the other process's installer.

## Settings and configuration

```bash
elvora settings list --json
elvora settings get <key> --json
elvora settings set <key> <value> --json
elvora settings reset <key> --json
elvora settings reset-all --yes --json
elvora config show --json
elvora config validate --json
elvora config export [--file <path>]
elvora config import <file> --yes
```

Only the allowlist in `SettingsCatalogue` is accepted. Values are type-checked (booleans, integers, ranges, allowed choices, and the theme's stored integer with friendly names). Changes go into the GUI's own `Elvora.preferences.v1` JSON in the `org.elvora.launcher` suite and post `Elvora.preferences.changed`; the running GUI reloads. `settings list` and `settings get` redact sensitive values (profile name and personal folders) and mark them `redacted: true`. `config show` is the privacy-safe view: it shortens folder paths and redacts personal/credential fields. `config export` keeps the structural values needed for a restore and redacts credentials. `config import` validates the complete known preference document before writing and backs up the previous preferences under `~/Library/Application Support/Elvora/CLI/Config Backups` before replacing.

## Logs

```bash
elvora logs [--lines <n>] [--level error|warn|info] [--since <time>] [--until <time>] [--filter <text>] [--game <id>] [--pid <pid>] [--operation <id>] [--error-code <code>] [--app] [--follow]
elvora logs search <query> [--lines <n>] [--json]
```

Reads bounded tails of game and unlock logs under `~/Library/Logs/Elvora`; `--app` adds macOS unified logging for `org.elvora.launcher`. Times accept `30s`, `30m`, `2h`, `1d`, ISO-8601 or `yyyy-MM-dd HH:mm:ss`. `--follow` streams matching lines until interrupted or `--timeout`; with `--json` it emits one envelope per line and honours `--pid`, `--operation` and `--error-code`. With `--output`, the streamed lines (and the human stop message) go to that file instead of stdout. `--lines` bounds the initial snapshot; new lines are never truncated. `--app` merges macOS unified logging. `--quiet` still emits a requested JSON stream. `--operation <id>` reads that operation's log tail when it has a log file; operation-log reads are bounded to a 2 MiB tail. Operation log lines have no per-line timestamp or severity, so `--since`, `--until` and `--level` exclude them rather than inventing metadata; `--filter`, `--pid` and `--error-code` still apply. Default output is 100 lines; maximum is 5,000.

## Diagnostics

```bash
elvora diagnostics health
elvora diagnostics errors [--game <id>] [--lines <n>] [--app]
elvora diagnostics crashes
elvora diagnostics stalls
elvora diagnostics collect [--destination <parent> | --output <exact-report-folder>]
```

Health combines launcher problem records, service paths, library connectivity and game diagnoses. Crashes list recent Elvora/game `.ips`/`.crash` files; a launcher record is only called a crash when it carries a real error or macOS report, and an unexplained exit is returned separately as `launcher_crash_unconfirmed`. `diagnostics errors` likewise does not treat a bare unconfirmed exit as an error. Stalls read `LauncherHealth` `problem.json` and only markers left by processes that are gone. Collect writes a privacy-reduced bundle to a chosen folder (default Desktop) and never uploads it: hostname removed, home paths `~`, mounted volume names `<volume>`, game/volume path components names only, and process command lines reduced to the executable name. `--output` names the report folder itself; `--destination` creates the timestamped bundle inside an existing parent. The bundle includes `resources.json` (CPU count, memory, load average, CLI/GUI process usage) and per-game `compatibility` in `library.json`.

## Compatibility and engine

```bash
elvora compatibility check <game-id> --json
elvora compatibility report <game-id> --json
elvora engine status
elvora engine capabilities
elvora engine inspect <game-id>
elvora engine self-test
```

Compatibility reports static blockers and warnings: Xbox/decoy/not installed, missing ARCANE, toolkit version, and the engine's own `hello` capabilities. It does not claim PS5 or Xbox compatibility. `status` is `not_tested` when no static blocker is found and `unsupported` when a blocker is found; `compatible` and `tested` are always false. A clean static report is not a successful compatibility result. Engine status runs ARCANE's real `hello`; inspect runs `arcane inspect` on the installed host executable or the source eboot; self-test runs ARCANE's bounded synthetic self-test and returns its exact exit code and bounded output.

## Backend and archives

```bash
elvora backend unwrap-self <input> <output> --yes
elvora backend check-self <input>
elvora backend plan <archive>
elvora backend unpack <archive> <folder> --yes
elvora backend apply-patches <patches> <eboot> --yes
elvora backend resolution-offsets <patches> <eboot>
elvora backend write-resolution <patches> <eboot> <WIDTHxHEIGHT> --yes
elvora backend pak-list <archive>
elvora backend pak-read <archive> --path <entry> [--output <file>]
elvora archives list [--directory <folder>] [--limit <n>]
elvora archives inspect <archive>
elvora archives unpack <archive> [<folder>] --yes
```

The backend commands call the existing Rust backend and its bounded codecs. Paths and output existence are validated; writes require confirmation. `pak-read` returns base64 only for entries up to 64 KiB unless `--output` is given. Archive unpack is refused when `ArchivePlan.refused` is non-empty.

## Controllers

```bash
elvora controller status
elvora controller devices
elvora controller inspect <device-id|name>
elvora controller sessions
```

Reads the GUI's connected-controller roster, connection kind, battery/charging, driver and player-one state. Controller start/stop/disconnect are not exposed; pairing and session secrets remain in the GUI. `controller sessions` reports that remote session credentials are not exposed rather than inventing them.

## Updates, account and tests

```bash
elvora updates check [--channel stable|nightly]
elvora account status
elvora self-test
elvora test core
elvora test backend
elvora test engine
elvora test game-library
elvora test all
elvora test simulation
elvora test simulation --run [--games <folder>] [--port <port>] [--hidden] [--allow-all]
```

`updates check` asks GitHub for a newer signed release of the installed app; downloading is not exposed. If no app bundle exists it fails with `APPLICATION_UNAVAILABLE` instead of claiming the standalone CLI is current. `account status` truthfully reports that Elvora is local-only. Test groups report the exact command, exit code, timeout and stdout/stderr tails; failing tests are never hidden. `test simulation` only labels and, with `--run`, starts the legacy `elvora-tool remote` pretend-launch server. That server never executes a game.

## Legacy commands

`elvora-tool` preserves `unwrap`, `scan`, `install <game-folder> <games-folder>`, `theme`, `toolkit-check`, `engines`, `update-check` and `remote`. Shared groups other than `install` are also available through it. Use `elvora` for the game-ID install command.