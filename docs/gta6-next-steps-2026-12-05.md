# GTA VI: next steps toward >30 fps and toward an ARCANE frame — 2026-12-05

> **Naming note (2026-12-07):** the Xbox layer formerly called **VX** is now **VORTEX**
> (Virtualized Orchestration Runtime for Translated EXecution). This plan keeps the name used at
> the time; code identifiers, environment variables and cache paths are unchanged.

This is a plan, not a result. It is built from the measured 2026-12-05 run
(`docs/gta6-frame-measurement-2026-12-05.md`), from the title's own frame-interval call, from
Rockstar's published 30 fps target and Digital Foundry's launch testing, and from a read-only look
at how VIctory implements the console present path. No step below claims an FPS it has not measured;
each says what it would prove and how it would be measured.

## What the evidence already fixes

- **The ceiling is the title's own call.** `victory_gpu::frame: frame interval interval=33.333ms`
  is `SetFrameIntervalX` being handed 33,333 µs. The GDK defines that call as the title setting "the
  frame interval in microseconds and the frame period in number of intervals" — a cadence the title
  chooses, which the runtime honours. Nothing downstream can shorten it without substituting the
  title's timing.
- **The title has no faster mode to ask for.** Rockstar's pre-load statement targets 30 fps on every
  console, and Digital Foundry's retail testing found no 40 or 60 fps option on PS5, PS5 Pro, Series
  X or Series S. There is no in-game switch that would make the title call the interval method with
  16,667 µs.
- **The one measured above-30 case is a defect, not a mode.** Digital Foundry tested the Xbox Quick
  Resume glitch: the cap comes off, Series X averages about 36 fps, and the simulation speeds up
  (cars and animations run fast). That is the same substitution `VICTORY_FRAME_HZ` would perform —
  the title's cadence replaced, game timing changed — which is why it is diagnostics-only and
  unshipped.
- **VX presents the title's own resources, not a swap chain.** VIctory's device table writes the
  console frame clock at slots 78–81 (`set_interval`, `schedule`, `wait`, `statistics`) and its
  queue table writes `PresentX` at `0x100`, with the frame-token submission at `0x118` for newer
  titles. Console titles render into committed resources and present them as planes; the title
  never creates an `IDXGISwapChain` (VIctory's own presenter keeps a hidden host swap chain).
- **ARCANE is further behind than "add a swap chain".** It had no presenter of any kind at the
  time of this note; a reusable Metal window presenter now exists for ARCANE's own
  software/synthetic frames (`arcane gpu-present`, `arcane run --present`), but no guest frame
  reaches it. At the time of this note its queue table was the 19-slot desktop layout; the newer
  38-slot console layout, including `SuspendX`/`ResumeX`, `SignalX`, `PresentX` and
  `ExecuteCommandListsX`, landed on 2026-12-20 (see `gta6-runtime-status.md`). Its device refuses
  slots 78/79, its command lists refuse every recorded rendering command, and its interpreter
  measures 2.1–4.8 million instructions per second.

## Recommended order

1. **A2 — measure ASTRIX against the 30 fps source.** It is the only path that can exceed 30
   genuinely, and its last measurement was below 30, so the gate comes before any polish.
2. **B1–B3 — quantify the two startup frames, find what they spend their time on, then remove it.**
   This is the improvement that is certainly available in the scene that runs today, and it is what
   "steady" should mean.
3. **C1 — ARCANE's own first frame.** Partly landed: the reusable Metal presenter, drawable,
   frame accounting and runtime software-frame delivery exist; a guest-rendered frame in that
   window remains.
4. **C2–C4 — the title's console present path as a diagnostic milestone**, if the project still
   values ARCANE's diagnostic path over VX work.
5. **Not C5–C6.** They are where the cost stops being proportional to the value.

## Path A — more displayed frames without touching the simulation

This is the only honest route to more than 30 *distinct* frames a second: leave the title at its own
cadence and interpolate on the host. ASTRIX Vision already exists for exactly this
(`Sources/AstrixVision`): ScreenCaptureKit source, a Metal compute kernel
(`vision_interpolate`) that warps two real frames toward the midpoint, scene-cut detection that
passes a real frame through, and separate source/generated counters. Its window picker already
recognises a GTA/VIctory/Wine/Scarlett window.

It has also already run on genuine GTA VI output through VIctory (release 0.6.0): 6.6 s of loading
and key-art, 82 source and 80 generated frames, **22.4 average displayed fps** (40 in the last
second), 12–21 ms GPU and 35–589 ms latency, where the 589 ms tick includes a synchronous evidence
export. That source was about 12 fps, so the pipeline roughly doubled it — but 22.4 displayed fps is
*below* the 30 fps source measured here. Whether it can hold 60 on a 30 fps source is untested,
which makes the measurement step a stop/go gate rather than a formality.

| Step | What it adds | What it proves | Cost |
| --- | --- | --- | --- |
| A1. Point it at the live scene | Re-run the existing capture path on the running VX window (0.6.0 used loading/key-art output) | That the pipeline sees the live 30 fps window and its counters are real | hours |
| A2. Measure it honestly | Record source, generated and displayed fps, added latency, scene-cut passthroughs and dropped frames over two minutes | Whether displayed fps exceeds the 30 fps source at all — if it does not, this path stops here | 1 day |
| A3. Pace the presentation | Present each generated frame on the display clock (`afterMinimumDuration`), never burst-then-stall | Frame pacing, not just an average: p99 interval at the display rate | 1–2 days |
| A4. Set the honesty boundary in the UI | Label source vs generated vs displayed everywhere, and never report generated fps as gameplay | That a generated frame is presentation, not simulation | hours |

The payoff is smoothness at unchanged simulation. The risks must be measured, not argued: added
latency (at least one source interval), ghosting on fast camera motion, and artifacts where the
kernel's confidence check fails. A2 is the gate: if displayed fps does not beat the source, or the
latency is unacceptable, the path stops there and says so.

## Path B — make the 30 fps that exists actually steady

This is what the original request asked for, and it is measurable in the scene that runs today.
The measured logs show two startup frames (53.7 and 47.1 ms default; 47.3 and 60.4 ms optimised) on
top of steady 33.3 ms frames. The runtime reports 463 title pipelines still being made at the first
frame, but that does not explain the spikes: the default log's startup frames carry only 8.2 and
15.0 ms of preparing + GPU, while the optimised 60.4 ms frame carries 29.4 ms, of which 27.3 ms is
GPU time.

| Step | What it adds | What it proves | Cost |
| --- | --- | --- | --- |
| B1. Quantify the startup frames | Five fresh runs per profile, `performance frames --warmup 0` and `--warmup 2` | Whether the two-frame spike repeats with the same values, and whether the optimised profile's 60.4 ms frame is stable | hours |
| B2. Find what the startup frames spend their time on | The runtime's own phase reports for the frames before the first steady one; today the default log's frames report 8.2 and 15.0 ms inside 53.7 and 47.1 ms, and the optimised 60.4 ms frame reports 29.4 ms (27.3 ms GPU) | What the unaccounted ~38 and ~32 ms in the default log are, and whether the optimised spike is GPU work — before anyone changes it | 1–2 days, in VIctory's domain |
| B3. Remove that cost from the first presented frames | Pre-create the pipelines or pre-warm the first present, once B2 says which one it is | That the 47–60 ms startup frames drop into the steady 33 ms band | days, VIctory-side; Elvora can only measure it |
| B4. Put a p99 budget on the scene | Report p99 and p99.9, not only p50/p95, from the same log | That "steady" is quantified: p99 ≤ 34.5 ms in this scene | hours |
| B5. Run the world where it fits | A host in VIctory's documented memory range (16 GB+), not this 8 GB M3 | Gameplay frame times at all; this machine risks the memory-pressure stall before the world loads | hardware |

B2–B3 are the changes that would visibly improve this exact scene, and they are VIctory changes, not
Elvora ones: Elvora's job is to keep the measurement honest and to report whether the spike moved.
The current log cannot say what the 32–45 ms is, and guessing would repeat the mistake this report
exists to avoid.

## Path C — ARCANE presents a frame (a diagnostic ladder, not a runtime)

ARCANE cannot be a real-time GTA VI runtime at 2–5 MIPS, and pretending otherwise would waste
months. It can still reach an honest "one frame" milestone, and each rung is useful evidence.

| Rung | What it adds | What it proves | Cost |
| --- | --- | --- | --- |
| C1. ARCANE's own presenter (partly landed) | A `CAMetalLayer` drawable and a Metal render pipeline; the bring-up triangle is drawn and counted as a frame. Presenter and runtime software-frame delivery now exist; guest frame delivery remains. | The layer/window/present plumbing and frame accounting, with no title involved | 1–2 days |
| C2. Console queue layout (landed 2026-12-20) | Grow the queue table from the desktop 19 slots to the 38-slot console layout (newer variant): `PresentX` at `0x100`, the frame-token submission at `0x118`, suspend/resume at `0xb8`/`0xc0` | The console queue extensions are accepted; single-plane `PresentX` presentation landed in the C4 update below | done |
| C3. Device frame clock | Slots 78–81: `SetFrameIntervalX`, `ScheduleFrameEventX`, `WaitFrameEventX`, `GetFrameStatisticsX`, with a real monotonic clock and frame tokens; the title's interval honoured exactly, no override | That the title's frame loop can run without a substituted cadence | 2–3 days |
| C4. Present a title resource (partly landed 2026-12-20) | Console titles have no swap chain: they present committed render-target planes through `PresentX`. Single-plane `PresentX` now validates the plane and resource format/state, samples the guest texture into a Metal drawable and records a first-present trace (`d3d12_present_probe` presents a 16x16 guest render target). Window delivery through `MetalPresenter::present_texture` and title-run verification remain. | A presented offscreen frame whose content came from a guest render-target resource; a frame drawn by the title still needs C5 | ~1 week |
| C5. Make the content real | Typed command lowering, PSO creation, root signatures, descriptor binding and RDNA→MSL for the title's actual draws | A frame that shows what the title drew | months |
| C6. Meet the clock | A threaded interpreter, then a JIT, to move 2–5 MIPS toward the order of magnitude a frame needs — an estimated 10⁸–10⁹ guest instructions, not a measured figure | Real-time frames at all: at today's rate one frame is minutes of execution | a project of its own |

C1 is the only rung that produces a frame this month, and it is honest: ARCANE presenting its own
triangle is a real frame, not a title frame. C2–C4 are worth doing because they convert "no
presenter" into "the title's present path is reachable and returns success", which is a much better
diagnostic than a refusal. C5–C6 are where the cost stops being proportional to the value, and the
recommendation is to stop before them while VX already runs the title.

## What I would not do

- **Ship `VICTORY_FRAME_HZ`.** It substitutes the title's interval, changes game timing, and is the
  same thing Digital Foundry measured in the Quick Resume glitch: more frames, wrong simulation.
- **Patch the title's interval call in a release build.** The cap is the title's declared cadence;
  overriding it in production is the defect above with better marketing.
- **Call ASTRIX output gameplay FPS.** A generated frame is presentation. The repository already
  forbids this in `docs/performance-lab.md`; Path A keeps that rule.
- **Build a JIT for GTA VI inside ARCANE now.** It is the only route to real-time ARCANE frames, and
  it is a multi-month project with no user-visible result until C5 is also done.

## The first three experiments, cheapest first

1. **One console-profile run.** Launch the same flat stage with `--console series-x` and read the
   `frame interval` line. Digital Foundry says no platform has a faster mode, so the expected result
   is 33.333 ms again — but the runtime's own log settles it for this build in one run, and if the
   title ever asks for 16,667 µs, that changes Path A from optional to urgent.
2. **Five warm-up cuts.** `performance frames --warmup 0` and `--warmup 2` over five fresh runs per
   profile, to turn the two startup frames into a distribution and decide whether B3 is worth a
   VIctory change.
3. **One ASTRIX capture of the live scene.** Source/generated/displayed counters and latency for
   two minutes of the menu scene. This is the first measurement that can honestly say "more than 30
   presented frames per second" without touching the simulation.

## Sources

- [Digital Foundry: GTA 6 on PS5, PS5 Pro, Series X and Series S](https://www.digitalfoundry.net/features/gta-6-ps5-vs-ps5-pro-xbox-series-x-and-series-s-which-console-plays-best)
  — 30 fps target on every console, no 40/60 mode.
- [Digital Foundry: GTA 6's unlocked frame-rate glitch tested](https://www.digitalfoundry.net/features/gta-6s-unlocked-frame-rate-glitch-tested-is-there-a-case-for-40fps)
  — cap lifted by an OS bug, ~36 fps average, simulation speeds up.
- [Xbox GDK: Simple 120 Hz sample](https://learn.microsoft.com/en-us/samples/microsoft/xbox-gdk-samples/simple120hz/)
  — `SetFrameIntervalX` sets the interval in microseconds; the display must support it.
- [Xbox GDK: Frame Pacing sample](https://learn.microsoft.com/en-us/samples/microsoft/xbox-gdk-samples/framepacing)
  — how CPU/GPU work, swap-chain buffers and Xbox frame scheduling interact.
- [SDL's Xbox D3D12 renderer](https://github.com/libsdl-org/SDL/blob/main/src/render/direct3d12/SDL_render_d3d12_xbox.cpp)
  — the real call shape: `SetFrameIntervalX`, then `ScheduleFrameEventX`.
- [XCL frame clock](https://raw.githubusercontent.com/xcl-dev/xcl/main/crates/xcl/src/hle/d3d12x/frame.rs)
  — device slots 78–81, frame tokens, `PresentX` naming the token.
- [xvalkyrie GDK notes](https://github.com/sammwyy/xvalkyrie/blob/main/docs/research/gdk-titles.md)
  — "there is no swap chain": committed resources presented as planes via `PresentX`.
- VIctory (read-only, not part of this repository): `crates/victory-gpu/src/device.rs` slots 78–81,
  `crates/victory-gpu/src/frame.rs` interval handling, `crates/victory-gpu/src/queue.rs` queue table
  (`PresentX` 0x100, frame-token submission 0x118, newer-layout shift from slot 14).
