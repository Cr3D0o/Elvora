# A Windows-game path in Elvora — scope and estimate

**Date:** 2026-12-09
**Status:** scoping only; no code written.
**Question:** Elvora can already start Wine through VORTEX. What would it take for an owned PC
title to appear in the library and launch, and how much work is it?

## 1. Short answer

The Wine that VORTEX starts is a real, working Wine (933 MB, Wine 11.0, built from CrossOver's GPL
source, with Apple D3DMetal 4.0b3). But VORTEX uses it to start **`victory.exe`**, the Xbox loader,
with `victory.sh run <title>.exe --console … --execute`. Elvora has no code that starts a plain
Win32 executable, no library record for one, and no launch/stop lifecycle for one.

A real Windows-game path is therefore a **new third platform**, not a flag on VORTEX:

| Layer | Today | Needed |
| --- | --- | --- |
| Library record | `Game` is a PS5 dump; `.xbox` is the one non-PS5 case | a `windows` executable case + an entry payload |
| Discovery | `sce_sys/param.json` + `eboot.bin`, or an Xbox PE marker | a store entry added by the user (and later a Steam library scan) |
| Runtime | `VXPlay` requires `victory.sh`, `victory.exe`, a profile and `appdata0.rpf` | a small Wine runtime layer: locate Wine, make/choose a prefix, start the exe, stop it |
| Launch state | `running` holds an `NSRunningApplication` | one run-state owner for a Mac app or a Wine process tree |
| UI | PS5 panels: trophies, updates, add-ons, engine settings | hide those for a Windows entry; show Play/Stop, logs, art, badge |
| CLI | `platform` is `"ps5"` or `"xbox"` | a third value and a Windows preflight |

The estimate, after the store question in §3, is in §5: **23–33 engineer-days (4.5–6.5 weeks)** for
one engineer to the first usable version, and **50–79 days (10–16 weeks)** to a defended beta. These
are estimates, not measurements.

## 2. What exists today (evidence)

### 2.1 The Wine is real, and it is outside the app

- `~/Documents/VIctory-macOS/target/wine-cx` — **933 MB**, `wine-11.0`, built from CrossOver 26.3.0
  GPL source by `tools/macos/build-crossover-wine.sh`; `lib/wine` has **only** `x86_64-unix` and
  `x86_64-windows`, so **no 32-bit PE support**.
- `lib/external/D3DMetal.framework` — 4.0b3, from Apple's Game Porting Toolkit 4.0 beta 3
  (`~/Downloads/Game_Porting_Toolkit_4.0_beta_3.dmg`, 104 MB); Apple's licence, not redistributable.
- `d3d12.dll`, `d3d12core.dll`, `dxgi.dll` are overridden to D3DMetal by `victory.sh`
  (`WINEDLLOVERRIDES="…;d3d12,d3d12core,dxgi=b"`). `d3d9/10/11` are Wine built-ins over **wined3d**
  (OpenGL). No DXVK, no DXMT, no MoltenVK is wired for Windows titles.
- `target/wineprefix-play` — 1.2 GB, one shared prefix; `victory.sh` runs `wineserver -k` before
  every run, so **one Wine title at a time in that prefix**.

### 2.2 VORTEX is Xbox-specific

- `AppModel.primaryAction` (`Sources/Elvora/AppModel.swift:2875`) routes `state == .xbox` to
  `playViaVX` (`:4368`), which calls `VXPlay.preparePlay` then `VXPlay.start`.
- `VXPlay.plan` (`Sources/ElvoraCore/VXPlay.swift:574`) requires `tools/macos/victory.sh`,
  `victory.exe`, a profile file and `appdata0.rpf` beside the exe, then runs the **script** with
  `["run", "Z:\\…\\<title>.exe", "--console", <series>, "--execute"]` (`:827`).
- `VXPlay.start` (`:907`) runs `Process(executableURL: plan.script)`; `stop` (`:978`) writes a quit
  file, waits, then runs `wineserver -k` and kills the process tree.
- Reusable pieces: `resolveWine` (`:1233`; honours `WINE`, else `target/wine-cx/bin/wine`),
  `checkD3DMetal` (`:1254`), the run lock (`VXRunLock.swift`), log tailing, and the stop pattern.
  **Not reusable:** the Xbox argv, the profile/console switches, the `appdata0.rpf` gate, and all
  `VICTORY_*` cache/evidence identity.

### 2.3 The launcher model is a PS5 dump

- `Game` (`Sources/ElvoraCore/GameLibrary.swift:3-37`): `titleID`, `name`, `version`, `icon`,
  `background`, `music`, `executable` (`.elf`, `.container`, `.unreadable`, `.xbox`), PS5 age
  levels, update/add-ons, decoy fields, `xbox: XboxImage?`. No platform field; platform is inferred.
- `inspect` (`:216-256`) returns nil unless `eboot.bin` + `sce_sys/param.json` parse, or the Xbox
  branch (`:230`) matches a console PE32+. `survey`/`visit` (`:114-214`) recurse three levels.
- Install writes `.Elvora/Games/<titleID alnum>-<hash>.app` and `.Elvora/Data/<…>` and needs the
  PS5 `Toolkit` (`Installer.swift:232-290, 629`). There is no install step for a Windows exe.

### 2.4 The launch lifecycle assumes a Mac app bundle

- `running: (game: Game, app: NSRunningApplication)?` (`AppModel.swift:571`). The tuple is read at
  **35 sites** across `AppModel.swift`, `SharePlay.swift`, `GameStop.swift`, `HomeMenus.swift`,
  `BroadcastPanel.swift` and `StartCover.swift`; **21 of them read `.app`**.
- `start` (`:2943`) opens the converted `.app` with `NSWorkspace` and sets `running` from the
  returned `NSRunningApplication`; stop asks that app to terminate (`GameStop.swift:12`).
- `bringGameFront` (`:601`) calls `app.activate()`; `hideWindows` and SharePlay's window capture
  also assume an app that macOS will activate. A plain Wine pid is not an app bundle: activation,
  hiding and capture for it are **unproven**.
- Already pid-based and reusable for Wine: `hasWindow(pid)` via `CGWindowList` (`:3400`),
  `watchForExit(pid)` via a process source (`:3341`), `gameProcess(under:)` (`:3370`), and
  `startingProcessPID` (`:1061`). A Wine window is owned by the Wine process, so these should work.
- `state(of:)` (`:1993`) and `GameState` (`:190-203`) need a platform mapping for Windows titles.

### 2.5 Surfaces that must change

- **UI:** library tile/detail in `HomeView.swift` (state badge `:558`, Play label `:790`, glyph
  `:840`), `Panels.swift:607-660` (PS5-only update/add-on and engine rows), `GameFiles.swift` (update
  and add-on rows), `Trophies.swift:64` (`sce_sys/trophy2`), `CompatPanel`, `EnginePanel`.
- **CLI:** `Sources/ElvoraCLI/Services.swift:106` (`platform = xbox ? "xbox" : "ps5"`),
  `elvora-launcher/Sources/ElvoraCLI/Commands2.swift:17,40,177` (Xbox refusals written as "not
  PS5"), `Commands.swift:476` (`platform_runtime`).
- **Steam:** `SteamPlan.game` (`Sources/ElvoraCore/Steam/SteamShortcuts.swift:346`) makes a shortcut
  that starts Elvora with `play:<titleID>`; the write path is reusable, the filter is not
  (`SteamPanel.swift:102` adds only unlocked PS5 games).
- Probably reusable, **unverified under Wine**: controllers (`Controllers.swift`, HID plus a
  running-app list), captures (ScreenCaptureKit on a window), hide-while-playing. Now playing is
  Spotify/Music only (`NowPlaying.swift:12-39`) and is independent of the game. Audio is untested
  here. Steam is not installed on this Mac, so a Steam scan is speculative.

## 3. How an owned PC title actually starts

This is the scope decision that moves the estimate. A Windows game is rarely one `exe` that runs
alone:

1. **DRM-free or already-installed game** (GOG offline installer, itch.io, an unpacked copy the user
   owns). Start `<game>.exe` with Wine. No store client. This is the only case the MVP can promise.
2. **Steam title.** Most owned PC libraries are Steam. A Steam build normally needs the **Windows
   Steam client** in the same prefix (login, updates, `steam_api` DLLs, 1–2 GB and a second window),
   or the title must run without the client. Elvora must not ship or emulate Steam.
3. **Other stores** (Epic, EA, Ubisoft). A launcher inside Wine plus its own login. Out of scope
   until measured.

So the MVP contract is: **"a title you own that starts from its own `.exe` with no store client"**.
Steam-client support is a beta workstream (B6), priced separately. The UI must say which case an
entry is, and refuse to promise the others.

The second half of this section is provisioning. A user with only Elvora has no Wine. Elvora cannot
ship Wine here (GPL build) or D3DMetal (Apple's licence). Options, in order of preference:

- **Point at an existing Wine** (VIctory checkout, CrossOver, WineHQ) and verify it: 64-bit PE tree,
  D3DMetal present, version reported. Works today on this Mac.
- **Guided setup**: a Settings panel that explains the three sources, opens their download pages in
  the browser, and re-checks. No download by Elvora.
- **A separate Elvora runtime package** later, if the licence review allows it. Not in this scope.

## 4. Recommended design

### 4.1 Model: one platform value, one payload

Add to `Game`:

```swift
public enum Platform: String, Codable, Sendable { case ps5, xbox, windows }
public var platform: Platform { … }            // derived from `executable`, not stored twice
public var windows: WindowsGame? = nil          // exe, arguments, working directory, art, store
```

`Executable` gains `case windows`. `WindowsGame` holds:
`executable: URL` (absolute), `arguments: [String]`, `workingDirectory: URL`, `store: Store`
(`.standalone`, `.steam`), `steamAppID: UInt32?`, `icon: URL?`.

Identity: keep `id` = the title's folder path (as today), and give `titleID` a stable synthetic value
`PC-<8 hex of FNV-1a of the standardised folder path>` so `merge`, `lastPlayed`, logs,
`bundleIdentifier` and Steam shortcuts keep working without a second key space.

Replace the scattered platform checks with one owner: `ConsoleEngine` becomes (or gains) the
`TitlePlatform` router used by `Services.swift:106`, `Commands2.swift:17,40,177`, `HomeView` and
`Panels`. One function decides PS5 / Xbox / Windows, one decides the runtime. Do not leave a fourth
`game.executable == .xbox` ternary in place.

`sameListing` (`GameLibrary.swift:187`) must compare the new fields; otherwise a rescan misses a
changed exe path.

### 4.2 Entry store: outside the game folder

A descriptor inside the title's folder fails on read-only or network volumes (Steam libraries are
often read-only). Store entries in
`~/Library/Application Support/Elvora/windows.json`, keyed by the standardised folder path:

```json
{ "entries": [ { "folder": "/Volumes/…/My Game", "exe": "bin/game.exe",
                 "arguments": [], "workingDirectory": "bin",
                 "store": "standalone", "steamAppID": null, "name": "My Game" } ] }
```

The library is `GameLibrary.survey` **plus** these entries: a separate `WindowsGames.load` result
merged into `GameLibrary.Library.games`, not a new games-folder recursion. That keeps PS5 scanning
untouched and avoids walking every Steam `common` folder on each scan.

**MVP:** an "Add Windows game…" sheet (folder picker → exe picker → name → art), then the entry
appears on the next scan. **Beta:** read Steam libraries (`libraryfolders.vdf` →
`steamapps/appmanifest_<id>.acf` → `installdir` → exe), with the Steam icon cached. The write path
is read-only; no game file is copied or changed.

Rules: never invent `sce_sys` data; the store is the source of truth; a missing volume shows the
title as disconnected, not deleted.

### 4.3 Runtime: a small `WineRuntime` layer

`Sources/ElvoraCore/WineRuntime.swift`:

1. **Locate** Wine: `ELVORA_WINE` → a `VICTORY_ROOT`/VIctory checkout's `target/wine-cx/bin/wine` →
   `/Applications/CrossOver.app/Contents/SharedSupport/CrossOver/bin/wine` → `wine` on `PATH`.
   Refuse with one clear message and the guided-setup panel when none is found.
2. **Check** the chosen Wine: 64-bit PE support, D3DMetal presence for D3D12, version. Show it in
   Settings → Engine beside ARCANE and VORTEX, as a third runtime row.
3. **Prefix:** one shared `~/Library/Application Support/Elvora/Wine/pc` for the MVP
   (per-game prefixes in Beta). Creating it is a first-run step with a progress row.
4. **Plan:** exe → `Z:\…` path, working directory, arguments, environment
   (`WINEPREFIX`, `WINEDLLOVERRIDES` for D3D12/DXGI, `MVK_CONFIG_SYNCHRONOUS_QUEUE_SUBMITS`,
   `ROSETTA_ADVERTISE_AVX`, `WINEDEBUG` when tracing), log at
   `~/Library/Logs/Elvora/Windows/<title>-<run>.log`.
5. **Start** `wine <exe>` directly (no shell script, no `victory.exe`), hold a run lock, record the
   pid, use `caffeinate -dim` as VORTEX does.
6. **Stop:** `wineserver -k` for that prefix, then a bounded SIGTERM/SIGKILL of the tree
   (`ChildProcesses.descendants` already exists). A Windows title has no clean "close window" API
   from the host; say so in the UI (the title may lose unsaved progress).

Do **not** put Wine or D3DMetal in `Elvora.app`: Wine here is a GPL build and D3DMetal is Apple's
non-redistributable evaluation framework. The existing VORTEX rule ("the user's separate checkout")
extends unchanged; the app ships a locator, a checklist and a re-check button, not the runtime.

### 4.4 One run-state owner

Do not keep `running` and a second `wine` session in parallel. Introduce one owner:

```swift
enum RunningTitle {
    case mac(game: Game, app: NSRunningApplication)
    case wine(game: Game, session: WineSession)   // pid, process, plan, stop
}
@Published private(set) var title: RunningTitle?
var running: (game: Game, app: NSRunningApplication)? { /* compatibility view */ }
```

- `running` stays as a **computed view** for the 21 `.app` readers; each one is checked: Mac app →
  as today; Wine → pid-based window/front/hide, and SharePlay capture only if the window has an
  owner pid.
- `stopRunningGame` (`GameStop.swift:12`) switches on `title`: Mac app → terminate; Wine → session
  stop, then the tree kill.
- Extend the one-run gate (`AppModel.swift:4379-4393`) so a PS5, Xbox or Windows title cannot run at
  the same time as another heavy title.
- `quitSteps` stops a Wine session like it stops VORTEX (`stopVXOnQuit`).

This is the highest-risk change: it touches 35 sites, and activation/hide semantics differ for a
non-bundled process. Budget the time to test each one.

### 4.5 Surfaces and honesty

Show: tile with a **Windows** badge, name, art (entry art → exe icon → neutral tile), Play, Stop,
logs, captures if verified, controller if verified, Now playing, last played, size.
Hide/disable: trophies, updates, add-ons, decoy state, PS5 engine settings, performance panel and
Steam copy until the title has a compatible identity.

CLI: `platform` becomes an enum (`"ps5" | "xbox" | "windows"`), `game info` adds
`windows: {exe, arguments, store}`, `game test` checks the exe and the runtime instead of
`eboot.bin`, `install` refuses a Windows entry with `UNSUPPORTED` (exit 4, the existing
`CLIError` code in `ElvoraCLI/Support.swift:92`), and `game launch` stays a GUI request.

## 5. Work breakdown and estimate

LOC are new or changed Swift; tests are new test functions. Days are implementation days for one
engineer, before the M0 spike (2–3 days) and a 15–20% verification margin; agent-assisted days are
roughly half, but verification and real-title QA do not shrink.

| # | Workstream | Main files | LOC | Tests | Days | Risk |
| --- | --- | --- | --- | --- | --- | --- |
| W1 | Platform model, entry store, one platform router, sameListing | `GameLibrary.swift`, new `WindowsGames.swift`, `ConsoleEngine.swift` | 650–950 | 40–60 | 2.5–3.5 | low |
| W2 | `WineRuntime`: locator, health check, prefix, plan, start, stop | new `WineRuntime.swift`, reuse `VXPlay` helpers | 700–1,000 | 30–45 | 3.5–5 | medium |
| W3 | One run-state owner; launch, stop, quit, one-run gate | `AppModel.swift`, `GameStop.swift`, `StartCover`, `SharePlay`, `HomeMenus`, `BroadcastPanel` | 500–800 | 25–40 | 4.5–6 | **high** |
| W4 | UI: Windows tile/detail, Add sheet, hide PS5 rows, Settings → Engine | `HomeView`, `Panels`, `GameFiles`, new `WindowsGameSheet` | 600–900 | 15–25 | 3–4 | medium |
| W5 | CLI: platform enum, info/test/install/launch guards | `Services.swift`, `Commands*.swift` | 250–400 | 10–15 | 1.5–2 | low |
| W6 | Steam shortcut variant and icon | `SteamShortcuts.swift`, `SteamPanel.swift` | 80–150 | 5 | 0.5–1 | low |
| W7 | Runtime provisioning: guided setup, re-check, prefix creation, setup log | new Settings flow, `WineRuntime` | 200–300 | 10–15 | 1.5–2.5 | medium |
| W8 | Docs, release notes, real-title QA | `docs/`, `releases/` | — | — | 1–2 | — |
| | **MVP total** | | **2,980–4,500** | **135–205** | **18–26** | |

Beta additions, priced separately:

| # | Workstream | Days |
| --- | --- | --- |
| B1 | Per-game prefixes, save folder backup/restore, prefix size reporting | 3–4 |
| B2 | Per-title compatibility presets (env, args, DLL overrides, resolution/frame cap) | 4–6 |
| B3 | Steam library scan (`libraryfolders.vdf` + appmanifest + art cache); standard layout, not installed on this Mac | 2–3 |
| B4 | Graphics backend option: DXMT or DXVK build, licence review, packaging, measurement (gated on M0; 8–15 is the honest range) | 8–15 |
| B5 | Hardening: TCC on external volumes, 8 GB memory policy, crash/deadlock reporting, docs | 5–8 |
| B6 | Windows Steam client inside the prefix (login, updates, `steam_api`, 1–2 GB, second window) | 5–10 |
| | **Beta total** | **27–46** |

Calendar: the table's 18–26 days, plus the M0 spike (2–3) and a 15–20% margin, give **23–33 working
days (4.5–6.5 weeks)** for one engineer; **12–20 supervised agent-days** with the repo's current
plan/implement/verify/review pipeline. Beta adds 27–46 days, so **50–79 days (10–16 weeks)** for one
engineer in total. Confidence: model/UI 85%, lifecycle 65%, graphics compatibility 40% until M0 is
measured.

## 6. Milestones and exit criteria

**M0 — Runtime spike (2–3 days, no app change).** Start one owned 64-bit, DRM-free Windows title
with the existing VIctory Wine from a shell script: `WINEPREFIX=… wine <exe>`, D3DMetal overrides on.
Measure: window appears, window takes the front, input, audio, fps/ms, quit, prefix size, log lines.
Exit: a one-page measurement and a backend decision (D3DMetal + wined3d vs add DXMT/DXVK). *This is
the only honest way to price the compatibility risk.*

**M1 — Entry in the library (6–8 days).** Store, model, tile, detail, Add sheet, CLI list. Play is
disabled with "runtime not set up" until M2. Exit: build, 40+ tests, screenshot review, PS5/Xbox
tests unchanged.

**M2 — Launch and stop (8–11 days).** Runtime locator and setup panel, prefix, Wine session, cover,
window handoff, activation, input, audio, log, Stop, quit-while-playing, one-run gate. Exit: one real
title starts and stops from the app; the window takes the front; no orphan `wine` or `wineserver`
after stop; launcher quit leaves nothing behind.

**M3 — Comfort (5–7 days).** Captures and overlay **only if M2 verified the window**; controller,
hide-while-playing, Steam shortcut, Settings → Engine runtime row. Exit: the title behaves like a
library entry in daily use, minus PS5-only panels.

**M4 — Beta (12–18 days).** Presets, per-game prefixes, Steam scan, a matrix of 5–8 owned titles
with measured results, docs. Exit: documented pass/fail per title, known-issues list, no claims
beyond the matrix.

## 7. Decisions required before coding

1. **Store contract.** MVP = titles that start from their own exe with no store client, or Steam
   client support in the first release? Recommendation: the former; B6 is a separate promise.
2. **Runtime source.** Reuse the user's VIctory checkout Wine (GPL, external) as the default, or
   require a separate Wine/CrossOver install? Recommendation: external root with a locator and
   guided setup, never bundled.
3. **Prefix policy.** One shared prefix for the MVP (cheap, one title at a time, shared `drive_c`)
   vs per-game prefixes (1.2 GB each, isolation). Recommendation: shared, per-game in Beta.
4. **Graphics.** Ship D3DMetal + wined3d and accept unknown D3D11 performance, or add DXMT/DXVK
   before promising anything? Recommendation: decide with M0 data; do not add a component first.
5. **Discovery.** Manual add only, or also a Steam library scan in the first release? Recommendation:
   manual in MVP, scan in Beta.
6. **Stop semantics.** Accept forced stop (may lose unsaved progress) with a clear warning, or add a
   Wine-side helper later? Recommendation: forced stop, stated in the UI.
7. **Compatibility promise.** Only 64-bit, no anti-cheat, no DRM circumvention, owned copies only.
   This must be in the UI and the release notes from the first build.

## 8. Risks and unknowns

- **D3D11 quality and speed** through wined3d/OpenGL is unmeasured on this Mac. It is the largest
  product risk; DXMT/DXVK is the usual answer but adds build, licence and packaging work.
- **32-bit titles** cannot run: the Wine build has no i386 tree. A large part of older PC libraries
  is 32-bit.
- **Anti-cheat titles** (EAC, BattlEye, some launchers) will not start under Wine. Say so before
  Play, not after.
- **Process ownership and activation.** Wine starts several host processes; stop must target the
  prefix and the tree, not one pid. macOS will not `activate()` a non-bundled Wine pid the way it
  activates a `.app`; `bringGameFront`, `hideWindows` and SharePlay capture need a Wine-tested
  replacement. Input (XInput/SDL) and audio are unmeasured here.
- **Steam** is not installed on this Mac; a Steam scan and a Steam-client prefix are both
  unvalidated. A client adds 1–2 GB per prefix and a second login window.
- **TCC and external volumes.** macOS asks about the drive; the game may start before the user
  answers. The PS5 launch script already waits (up to 3 s); a Wine launch needs the same window.
- **Memory.** The machine has 8 GB. VORTEX already runs one heavy title at a time; the same gate must
  cover Windows titles.
- **Saves** live inside the prefix (`drive_c/users/<user>/…`), not beside the game. Backup, restore
  and "delete prefix" need explicit UI, or a reinstall loses them.
- **Licences.** Wine is GPL (source offer if ever bundled); Apple D3DMetal is not redistributable;
  Steam content is the user's own. No DRM work of any kind.

## 9. Non-goals

Not a general PC compatibility layer; not the Steam client inside Elvora; not anti-cheat or DRM
support; not 32-bit until the Wine build can do it; not automatic game updates or DLC; not a claim
that a title runs until the matrix says so.

## 10. Recommended first move

Run **M0** before writing app code: one owned 64-bit, DRM-free title, the existing Wine, a shell
script, a measurement page. It costs 2–3 days and answers the question that can change the whole
estimate (graphics). If M0 is acceptable, build W1 → W2 → W3 in that order; the UI can follow once
the model and the run-state owner are real.
