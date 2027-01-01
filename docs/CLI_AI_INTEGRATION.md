# Elvora for AI agents

Elvora is model-independent. Any agent that can run a process can discover, inspect and operate it with text. No screenshots, browser automation, vision model, provider SDK or agent framework is required.

## The loop

1. `elvora capabilities --json` — learn the actual commands, arguments, side effects, confirmation rules and GUI requirements once.
2. `elvora status --summary --json` — get a small picture of the app, library, engine and GUI connection.
3. Ask targeted questions with the smallest command that answers them.
4. Before a modifying command, read its `data`/schema and pass `--yes` only when the user has authorized it.
5. For long work, keep the returned `operation_id` and inspect it; do not poll faster than once a second.

```bash
elvora capabilities --json
elvora status --summary --json
elvora games list --json
elvora game info "<game-id>" --json
elvora game test "<game-id>" --json
elvora logs --level error --lines 100 --json
```

## Reading the envelope

```json
{"success":true,"command":"status","data":{"app":{"running":false}},"error":null,"metadata":{"cli_version":"1.0.0","schema_version":1}}
```

- `success` says the command produced a result. A preflight can have `success: true` and `exit code 6`; read `data.status` and the exit code. A `not_tested` status is not a pass.
- `error.code` is stable and compact. `error.details` contains bounded context.
- `metadata.schema_version` gates parsing. `metadata.elapsed_ms` helps avoid repeated slow calls.
- Game IDs are stable folder paths. Prefer them over titles. Use title IDs for user-facing references.

## Intents to commands

| Intent | Command |
|---|---|
| What is Elvora doing? | `status --summary --json` |
| Is the GUI open? | `status --summary --json` → `data.gui_connected` |
| Which games exist? | `games list --json` |
| Is this game installed? | `game info <id> --json` → `state`, `installed`, `outdated` |
| Can it be launched? | `game test <id> --json` → `status`, `compatible`, `tested`, `checks` |
| Install it | `install inspect <id> --json`, then `install <id> --yes` |
| Launch it | `game launch <id> --start-app --json` |
| Is it actually running? | `game status <id> --json` or `processes list --json` |
| Stop it | `game stop <id> --yes` |
| Why did it fail? | `logs --level error --game <id> --json`, `diagnostics errors --json` |
| What changed? | `operations list --json` |
| Change a setting | `settings set <key> <value>` |
| Make a support report | `diagnostics collect --destination <folder>` |

## Launch semantics an agent must respect

The accepted launch response is deliberately not a success claim:

```json
{
  "launch_state": "request_accepted",
  "observed_state": "starting",
  "pid": 4711,
  "note": "The request was accepted by Elvora. This is not proof that the game reached a startup screen."
}
```

Use `game status` after a short delay. States are observed from the GUI, not invented. Xbox titles use VORTEX, which drives the VIctory runtime (the in-repository checkout at `elvora-launcher/rust/victory/` when built, or a checkout set with `VICTORY_ROOT`) as a separate process; ARCANE is early-stage, and a process existing or a request being accepted is not the same as a playable game.

`elvora test simulation` is only the legacy remote interface's pretend-launch mode. Never report a simulation as a real launch.

`game test` and `compatibility check` are static. Their `compatible` and `tested` fields are always false. A `not_tested` result is not a compatibility pass. `game test` reports `not_tested` when no critical static check fails and does not expose a `ready` success signal.

## Token and time efficiency

- Use `status --summary` when a detailed snapshot is unnecessary. With the GUI closed it returns `null` library counts and does not scan; use `library status` or `status --detailed` when counts are needed.
- Use `games list --search` or `--limit` instead of fetching a huge library.
- Use `logs --lines 100 --level error --since 30m`; never fetch unbounded logs.
- Use `game info` for one game rather than listing every game to find it.
- Use `capabilities --json` once and cache the command schema for the session.
- Prefer one `diagnostics health` over repeated health probes.
- Do not poll `operations status` faster than once per second; `operations wait` blocks until completion or timeout.

## Error handling examples

| Error code | Agent action |
|---|---|
| `GAME_NOT_FOUND` | Re-read `games list --search`, use the stable ID. |
| `ALREADY_INSTALLED` | Do not reinstall; inspect or launch. |
| `COMPATIBILITY_FAILURE` | Read `game test` checks; fix the named blocker. |
| `APPLICATION_UNAVAILABLE` | Open Elvora or use `--start-app` for launch. |
| `OPERATION_STILL_RUNNING` | Wait longer or inspect the operation; do not start a second identical operation. |
| `UNSUPPORTED` | Stop. Read `capabilities`; do not simulate the operation. |

## Confirmation and safety

Every command that writes or affects user state exposes `modifies_user_data`, `destructive` and `confirmation_required` in `capabilities`. Non-interactive callers must pass `--yes` for confirmed actions; without it the CLI exits 2 and changes nothing. `--dry-run` is available for installation and library removal. Library removal never deletes files. Installation preserves the original dump and existing `.Elvora` data by using the application's own installer.

Agents must not:

- treat `game launch` as a completed start;
- call `elvora-tool remote` and report a pretend game as real;
- use backend commands on arbitrary user paths without the user's request;
- upload the diagnostic bundle automatically;
- expose controller pairing or session secrets;
- run destructive commands without the user's authorization.

## MCP evaluation

An MCP wrapper is optional and not shipped. The CLI already satisfies the same requirements and remains usable without an AI platform. A future MCP server should call the same `ElvoraCLI`/`ElvoraCore` services and the same GUI control socket, with the same confirmation and redaction rules; it must not open a second state store or execute arbitrary shell commands.

If an MCP server is added, the natural tool names map directly to existing commands:

`get_application_status` → `status`; `list_games` → `games list`; `get_game_info` → `game info`; `add_game_directory` → `library add-directory`; `scan_library` → `library scan`; `install_game` → `install`; `launch_game` → `game launch`; `stop_game` → `game stop`; `get_operation_status` → `operations status`; `read_logs` → `logs`; `search_logs` → `logs search`; `get_settings` → `settings list`; `update_setting` → `settings set`; `get_engine_status` → `engine status`; `run_diagnostics` → `diagnostics collect`; `get_controller_status` → `controller status`.

Because those tools do not yet exist, do not claim an MCP endpoint is available. Use the CLI directly.

## Minimal system prompt for an agent

> Elvora has a documented CLI. Run `elvora capabilities --json` before acting. Use `--json` for decisions, respect exit codes and confirmation flags, prefer `status --summary`, and never claim a game is running from a launch request alone. Check `game status` or `processes list` for observed state. Never report `test simulation` as a real game.