# Elvora CLI architecture

## One application, two interfaces

```text
                 User / AI agent
                         |
             +-----------+-----------+
             |                       |
        SwiftUI GUI               elvora CLI
             |                       |
             +----------+------------+
                        |
                 ElvoraCore services
   GameLibrary, Installer, GameLog, LauncherHealth,
   ArcaneEngine, RustBackend, Updates, PreferencesStore
                        |
        +---------------+----------------+
        |               |                |
   Rust backend       ARCANE          macOS services
```

The GUI is still the application. The CLI is another caller of the same core services. The GUI's `AppModel` owns launch/session state, so those actions travel through a local control channel rather than being reimplemented in the CLI.

## Targets

| Target | Role |
|---|---|
| `ElvoraCore` | Existing application services, plus `AppControl.swift` and `PreferencesStore.swift`. |
| `ElvoraCLI` | Shared command parser, schemas, dispatch, JSON envelope, services and command implementations. |
| `ElvoraCommand` | The tiny executable that calls `ElvoraCLI.run()`; product name `elvora-cli`. |
| `elvora-tool` | Legacy executable, now also dispatching the new shared groups without changing its old commands. |
| `Elvora` | SwiftUI launcher; starts `AppControlServer` when the normal persistent session starts. |

The product is `elvora-cli` because `Elvora` and `elvora` refer to the same path on a case-insensitive macOS filesystem. The app bundle installs it under `Contents/Resources/cli` with public wrappers named `elvora` and `elvora-tool`.

## Shared preferences

`ElvoraPreferences` reads the same `UserDefaults` suite (`org.elvora.launcher`) and the same JSON key (`Elvora.preferences.v1`) as the GUI. The CLI deliberately does not define a second `Preferences` model: it edits the JSON document by key so fields added by a newer GUI survive. `settings` uses an allowlist of types, ranges and choices; unknown keys are rejected. After a write it posts `Elvora.preferences.changed` through `DistributedNotificationCenter`; `AppModel` reloads the GUI and rescans the library. The packaged GUI's `UserDefaults.standard` is this same suite because its bundle identifier is `org.elvora.launcher`.

## Local control channel

`AppControlProtocol` is a versioned JSON protocol over a same-user Unix-domain socket at `~/Library/Application Support/Elvora/control.sock`.

- Socket file mode 0600; containing folder mode 0700.
- A 4-byte big-endian length prefix and a bounded frame (4 MiB, enough for a full library snapshot).
- Closed request enum: `status`, `games`, `rescan`, `select`, `launch`, `stop`.
- Protocol version check on request and reply.
- Stale socket is removed only after a live probe fails; a live second server is refused.
- A dedicated blocking accept loop serves each client on its own worker, so one slow client cannot stop later connections. This was found by a real GUI/CLI smoke test and fixed.
- Read/write timeouts, `SO_NOSIGPIPE`, and no shell/command execution.

The server is started by `AppModel.startControlServer()` and stopped on termination. The snapshot reads live `AppModel` state, including selected game, library folders, running PID, starting game, progress and controllers. The actions call the same methods the GUI buttons call: `rescan`, `selected =`, `play(game)`, `cancelStart()` and `stopRunningGame()`.

The CLI uses `AppControlClient`; a missing socket is reported as `APPLICATION_UNAVAILABLE` (exit 10), not as a fake local launch.

## Headless services

Commands that do not need the GUI call `ElvoraCore` directly:

- `GameLibrary.survey` / `GameLibrary.merge` / `LibraryFolders` for library reads and folder edits.
- `Installer.plan`, `Toolkit.locate`, `FreeSpace`, `UnlockSpace` and `Installer.run` for installs.
- `GameLog`, `Diagnosis`, `LauncherHealth` for logs and health.
- `ArcaneEngine` and `RustBackend` for engine/backend operations.
- `GameArchives`, `Updates`, `SelfUnwrap` for archives, updates and SELF inspection.

No scan, conversion, disk-space or launch algorithm was copied into the CLI.

## Operations

`OperationsStore` persists a bounded list of CLI-started operations in `~/Library/Application Support/Elvora/CLI/operations.json` with atomic writes and an in-process lock. It records type, game, title ID, status, stage, measured fraction, timestamps, owning PID, exit code, error code, message, log reference and output path. It is not a database and does not claim cross-process cancellation. `operations wait` polls at 0.5 s, detects an owner that disappeared, and returns exit 11 while still running.

## JSON output

`CLIOutcome` carries data, human text, an optional `CLIError` and an exit code. `makeEnvelope` adds CLI/schema version, elapsed time and optional verbose app/executable metadata. `jsonSafe` converts Foundation dates, URLs, data, sets and non-string dictionary keys to stable JSON forms; this prevents a whole response from disappearing because one model value was not directly serialisable. `--output` writes with atomic replacement and creates parent folders.

## Command definitions

`CLICommandSpec.specs` is the single source for help, `commands`, `capabilities`, aliases and matching. Each spec states arguments, options, read-only/modifying/destructive, confirmation, GUI requirement, asynchronous and implemented status. `capabilities --json` exposes this without source access. The implementation dispatches by canonical command name; aliases such as `launch`, `unlock` and `games` resolve to one path.

## Security boundaries

- No arbitrary shell command from game metadata, archive names or configuration.
- No network listener and no remote command execution.
- Path existence/readability checks, output-existence refusal, archive path refusal and bounded pak reads.
- Confirmation for installs, stops, config replacement and modifying backend/archive operations.
- Controller pairing/session credentials are not in snapshots.
- Diagnostic bundles remove the hostname and shorten paths to names; `config show` shortens paths, while `config export` keeps the paths needed for a restore and redacts credentials only.

## Known limits

- `game test-runtime` is unsupported because there is no reliable verified startup milestone to report.
- Controller lifecycle commands are not exposed; they belong to the GUI lifecycle.
- An install started by one CLI process cannot be cancelled by another process; the store makes this explicit instead of pretending.
- Xbox play is the GUI's VORTEX path, not `game launch`; the CLI does not silently route an Xbox title onto the PS5 launch path.
- ARCANE remains early-stage; launch acceptance is not a compatibility or playability claim.
- MCP is not shipped; the CLI is the model-independent integration point.

## Verification

- `Tests/ElvoraCLITests` covers parsing, alias resolution, schema coverage, JSON envelope, JSON safety, settings validation, time parsing and exit codes.
- Read-only smoke tests run against the real library and packaged app.
- The GUI/CLI channel is tested by launching the SwiftUI app, querying `status`, and observing the same live PID/library state.
- The release bundle contains `elvora-cli`, the legacy `elvora-tool`, and public wrappers; codesign verifies the app.