// Streaming reader for VIctory / Larp tracing logs. One instance per log.
// Only newline-terminated records are committed. A summary can acquire
// telemetry from later records without changing its position in rows.
(() => {
    'use strict';
    const MAX_LINE = 65536;
    const MAX_ROWS = 180;
    const WINDOW_MS = 1500;
    const ANSI = /\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;
    const STAMP = /\b\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)/;
    const RELEVANT = /ms\/frame|mesh runs per frame:|VICTORY_CARD_HASH_BATCH:|texture aliases per frame:|textures picked by index, the queue:|recording per frame|after a present |the card's clock per frame|the card's own stamps per frame|copies in the card's memory|indirect mesh dispatches|waits for every earlier shader write|reused global UAV waits per frame|GPU timing coverage per frame|kinds together:|preparing per frame, the submitting thread|video memory as the system counts it|card memory, the system's count|shader writes looked for on the CPU|steps done on the card instead of waiting|shader:?\s+does not translate|A\/B phase|VIctory pulse /i;

    function number(value) {
        if (value == null || value === '') return null;
        const n = Number(value);
        return Number.isFinite(n) ? n : null;
    }

    function read(line, pattern) {
        return number(pattern.exec(line)?.[1]);
    }

    function rate(n, dt) {
        return n !== null && dt > 0 ? n / dt : null;
    }

    function omissionCounters(line, n) {
        const profile = read(line, /\bomitted_profile=(\d+)\b/);
        const building = read(line, /\bomitted_wait=(\d+)\b/);
        const other = read(line, /\bomitted_other=(\d+)\b/);
        if (!(n > 0 && [profile, building, other].every(Number.isSafeInteger))) return {};
        const total = profile + building + other;
        if (!Number.isSafeInteger(total)) return {};
        return {
            dropProfile: profile / n, dropCompiling: building / n, dropOther: other / n,
            profilePct: total ? 100 * profile / total : null,
        };
    }
    function textureCounters(line) {
        const bytes = read(line, /\btex_bytes=(\d+)\b/);
        const limit = read(line, /\btex_limit=(\d+)\b/);
        if (!Number.isSafeInteger(bytes)) return {};
        const full = read(line, /\btex_full=(\d+)\b/);
        const released = read(line, /\btex_released=(\d+)\b/);
        const remade = read(line, /\btex_remade=(\d+)\b/);
        return {
            texMiB: bytes / 1048576,
            texLimit: Number.isSafeInteger(limit) ? limit / 1048576 : null,
            texPct: Number.isSafeInteger(limit) && limit > 0 ? 100 * bytes / limit : null,
            texFull: Number.isSafeInteger(full) ? full : null,
            texReleased: Number.isSafeInteger(released) ? released : null,
            texRemade: Number.isSafeInteger(remade) ? remade : null,
        };
    }

    function parsePulse(line, t) {
        const fields = Object.create(null);
        for (const match of line.matchAll(/\b([a-z_]+)=(\d+(?:\.\d+)?)(?=\s|$)/g)) {
            fields[match[1]] = number(match[2]);
        }
        const n = fields.frames ?? null;
        const dt = fields.elapsed_us == null ? null : fields.elapsed_us / 1e6;
        if (n === null || dt === null) return null;
        return {
            t, fps: fields.fps ?? null, ms: fields.ms ?? null, prep: fields.prep ?? null,
            copy: fields.copy ?? null, tex: fields.tex ?? null, gpuWait: fields.gpu_wait ?? null,
            back: fields.back ?? null, draw: fields.draws ?? null, dropped: fields.dropped ?? null,
            indirect: fields.indirect ?? null, n, dt, rate: rate(n, dt),
        };
    }

    function summary(line, t, previous, shaderFails) {
        const head = /\b(\d+(?:\.\d+)?) fps,\s*(\d+(?:\.\d+)?) ms\/frame\b/.exec(line);
        if (!head) return null;
        // New builds carry the exact present window even without the full
        // diagnostic crate. Never bridge a missing summary with a guessed
        // duration when an explicit interval is present.
        const frames = read(line, /\binterval_frames=(\d+)\b/);
        const us = read(line, /\binterval_us=(\d+)\b/);
        const n = us > 0 && Number.isSafeInteger(frames) ? frames : null;
        const dt = n !== null ? us / 1e6 : previous && t > previous.t ? (t - previous.t) / 1000 : null;
        const samples = read(line, /\bframe_samples=(\d+)\b/);
        const within = read(line, /\bwithin_50ms=(\d+)\b/);
        const p90 = read(line, /\bp90_us=(\d+)\b/);
        const max = read(line, /\bmax_us=(\d+)\b/);
        const spacing = samples > 0 && samples <= n && within !== null && within <= samples &&
            p90 !== null && max !== null && p90 <= max;
        const direct = read(line, /\bdirect_cs=(\d+)\b/);
        const compute = read(line, /\bindirect_cs=(\d+)\b/);
        const graphics = read(line, /\bindirect_graphics=(\d+)\b/);
        const skipped = read(line, /\bskipped_indirect=(\d+)\b/);
        const calls = [direct,compute,graphics,skipped].every(Number.isSafeInteger) && n > 0;
        return {
            t, fps: number(head[1]), ms: number(head[2]),
            prep: read(line, /([\d.]+) (?:ms )?preparing:/),
            copy: read(line, /copies ([\d.]+) ms/),
            tex: read(line, /textures ([\d.]+) ms/),
            gpu: read(line, /([\d.]+) (?:ms )?on the GPU/),
            back: read(line, /([\d.]+) (?:ms )?copying back/),
            draw: read(line, /(\d+) draws\/frame/),
            dropped: read(line, /dropped (?:per frame:\s*)?(\d+) without a host pipeline/),
            pending: read(line, /\((\d+) being made\)/),
            indirect: read(line, /(\d+) indirect\b/),
            ...textureCounters(line),
            ...omissionCounters(line, n),
            n, dt, rate: rate(n, dt), wait: null, own: null, budget: null, shared: null,
            ...(calls ? {
                directCS: direct / n, indirectCS: compute / n, indirectGraphics: graphics / n,
                indirectRecorded: (compute + graphics) / n, indirectSkipped: skipped / n,
                indirectPct: compute + graphics + skipped > 0 ?
                    100 * (compute + graphics) / (compute + graphics + skipped) : null,
            } : {}),
            frameSamples: spacing ? samples : null, within50: spacing ? within : null,
            at50: spacing ? 100 * within / samples : null,
            frameP90: spacing ? p90 / 1000 : null, frameMax: spacing ? max / 1000 : null,
            busy: read(line, /the card about ([\d.]+)% busy/),
            idle: null, gpuWait: null, heapWait: null, refresh: null, scanMB: null,
            guard: null, fills: null, shaderFails, ab: null,
        };
    }

    function telemetry(line) {
        // The two counts always travel together. Ratios cover only these
        // eligible bounded calls, not every indirect operation on the GPU.
        if (line.includes('mesh runs per frame:')) {
            const match = /mesh runs per frame: (\d+(?:\.\d+)?) ExecuteIndirect calls, (\d+(?:\.\d+)?) further bounded records appended\b/.exec(line);
            if (!match) return null;
            const meshCalls = number(match[1]), meshAppended = number(match[2]);
            const total = meshCalls + meshAppended;
            if (!(meshCalls > 0) || meshAppended === null || !Number.isFinite(total)) return null;
            return { meshCalls, meshAppended, meshReduced: meshAppended / total * 100 };
        }
        if (line.includes('VICTORY_CARD_HASH_BATCH:')) {
            const hashJoined = read(line, /VICTORY_CARD_HASH_BATCH: (\d+(?:\.\d+)?) fewer pre-submission dispatches per frame\b/);
            return hashJoined === null ? null : { hashJoined };
        }
        if (line.includes('texture aliases per frame:')) {
            const m = /texture aliases per frame: ([\d.]+) copies, ([\d.]+) direct, ([\d.]+) MiB staged, ([\d.]+) reused, ([\d.]+) skips after a source read, ([\d.]+) extra refreshes\b/.exec(line);
            if (!m) return null;
            const values = m.slice(1).map(number);
            if (!values.every(Number.isFinite)) return null;
            const [copies, direct, staged, reused, skips, refreshes] = values;
            if (direct > copies || refreshes > copies || skips > reused) return null;
            return {
                aliasCopies: copies, aliasDirect: direct, aliasStaged: staged, aliasReused: reused,
                aliasReadSkips: skips, aliasRefresh: refreshes,
            };
        }
        if (line.includes('textures picked by index, the queue:')) {
            const total = read(line, /the queue: (\d+) slots/);
            const due = read(line, /(\d+) of them due/);
            if (!Number.isSafeInteger(total) || !Number.isSafeInteger(due) || due > total) return null;
            return {
                texSlots: total, texDue: due,
                texAge: read(line, /oldest written (\d+) frames ago/),
                texAway: read(line, /(\d+) waiting for their memory/),
            };
        }
        if (line.includes('recording per frame')) {
            return {
                n: read(line, /recording per frame \((\d+) frames?\)/),
                wait: read(line, /([\d.]+) ms waiting for pipelines/),
                guard: read(line, /\bguards ([\d.]+) ms/),
            };
        }
        if (line.includes("the card's clock per frame")) {
            const idle = read(line, /nothing of ours queued ([\d.]+) ms/);
            const prep = read(line, /([\d.]+) ms of that while the submitting thread was working/);
            return {
                idle,
                busy: read(line, /the card about ([\d.]+)% busy/),
                gpuWait: read(line, /stood waiting for the card ([\d.]+) ms/),
                ...(prep !== null && idle !== null && prep <= idle ? {prepIdle: prep} : {}),
            };
        }
        if (line.includes('after a present ')) {
            return {
                first: read(line, /after a present ([\d.]+) ms until the first list call/),
                firstSubmit: read(line, /([\d.]+) ms until the first submission/),
            };
        }
        if (line.includes('preparing per frame, the submitting thread')) {
            return {
                refresh: read(line, /refreshes ([\d.]+) in \d+ flushes/),
                heapWait: read(line, /at the end ([\d.]+) waiting for the heaps' records/),
            };
        }
        if (line.includes('video memory as the system counts it')) {
            return {
                budget: read(line, /card's own: budget (\d+) Mi?B/),
                own: read(line, /card's own: budget \d+ Mi?B, in use (\d+) Mi?B/),
                shared: read(line, /shared with the card: budget \d+ Mi?B, in use (\d+) Mi?B/),
            };
        }
        if (line.includes("card memory, the system's count")) {
            return {
                own: read(line, /card's own in use (\d+) Mi?B/),
                budget: read(line, /of a budget of (\d+) Mi?B/),
                shared: read(line, /shared with the card in use (\d+) Mi?B/),
            };
        }
        if (line.includes('shader writes looked for on the CPU')) {
            const windows = read(line, /([\d.]+) Mi?B compared in \d+ ranges of windows/);
            const buffers = read(line, /([\d.]+) Mi?B in \d+ ranges of title buffers/);
            // Both counters are reported to tenths of a MiB.
            return { scanMB: windows === null || buffers === null ? null :
                Math.round((windows + buffers) * 10) / 10 };
        }
        if (line.includes("indirect mesh dispatches:")) {
            return {
                requestedGroups: read(line, /(\d+) groups asked per frame/),
                emptied: read(line, /([\d.]+) indirect records a frame ran empty/),
            };
        }
        if (line.includes("waits for every earlier shader write") || line.includes("reused global UAV waits per frame")) {
            return {
                groupWaits: read(line, /(\d+) for the title's barrier groups/),
                clamps: read(line, /(\d+) indirect commands bounded/),
                reusedWait: read(line, /reused global UAV waits .*?title ([\d.]+)/),
                reusedClamp: read(line, /reused global UAV waits .*?batch ([\d.]+)/),
            };
        }
        if (line.includes("GPU timing coverage per frame")) {
            return {
                timedCalls: read(line, /([\d.]+) measured/),
                overwritten: read(line, /([\d.]+) overwritten/),
                overCapacity: read(line, /([\d.]+) beyond query capacity/),
                unavailable: read(line, /([\d.]+) unavailable/),
            };
        }
        if (line.includes("kinds together:") && line.includes("timing run")) {
            return {
                timedTotal: read(line, /kinds together: ([\d.]+) ms/),
                timedIndirect: read(line, /\bindirect ([\d.]+) ms/),
                timedCompute: read(line, /\bdispatch ([\d.]+) ms/),
                timedClamp: read(line, /\bclamp ([\d.]+) ms/),
                timedMesh: read(line, /\bmesh ([\d.]+) ms/),
                timedAlias: read(line, /\balias ([\d.]+) ms/),
            };
        }
        if (line.includes("host copies in the card's memory:")) {
            const checked = read(line, /(\d+) pieces compared on the card/);
            const fetched = read(line, /(\d+) of them fetched/);
            return {
                checked, fetched,
                fetchedPct: checked > 0 && fetched !== null ? 100 * fetched / checked : null,
                uploadMB: read(line, /([\d.]+) Mi?B sent up in \d+ ranges/),
                readbackMB: read(line, /of them fetched \(([\d.]+) Mi?B\)/),
                fetchWait: read(line, /more waits for the card \(([\d.]+) ms\)/),
            };
        }
        if (line.includes("our passes over copies in the card's memory per frame")) {
            return {
                hashPasses: read(line, /(\d+) hash passes/),
                hashPieces: read(line, /hash passes over (\d+) pieces/),
                comparePasses: read(line, /(\d+) compare passes/),
            };
        }
        if (line.includes("the card's own stamps per frame:")) {
            return {
                cardWork: read(line, /working ([\d.]+) ms/),
                cardGap: read(line, /idle between them ([\d.]+) ms/),
            };
        }
        if (line.includes('steps done on the card instead of waiting')) {
            return { fills: read(line, /([\d.]+) fills,/) };
        }
        return null;
    }

    globalThis.VictoryParser = class VictoryParser {
        constructor() {
            this.rows = [];
            this.pulse = null;
            this._tail = '';
            this._skip = false;
            this._recent = [];
            this._nearest = new WeakMap();
            this._failed = new Set();
            this._phaseEnd = -Infinity;
            this._lastFill = null;
        }

        push(text) {
            let start = 0;
            while (start < text.length) {
                const newline = text.indexOf('\n', start);
                const end = newline < 0 ? text.length : newline;
                if (this._tail.length + end - start > MAX_LINE) {
                    this._skip = true;
                    this._tail = '';
                }
                if (!this._skip) this._tail += text.slice(start, end);
                if (newline < 0) break;
                if (!this._skip) this._line(this._tail);
                this._tail = '';
                this._skip = false;
                start = newline + 1;
            }
            return this;
        }

        _line(raw) {
            const line = raw.includes('\x1b') ? raw.replace(ANSI, '') : raw;
            if (!RELEVANT.test(line)) return;
            if (/shader:?\s+does not translate/i.test(line)) {
                const hash = /\bhash\s*=\s*["']?(?:0x)?([a-f\d]{16})\b/i.exec(line)?.[1];
                if (hash && this._failed) {
                    this._failed.add(hash.toLowerCase());
                    // An unbounded stream of new hashes cannot be counted
                    // exactly in bounded memory. Report unknown on overflow.
                    if (this._failed.size > 16384) this._failed = null;
                }
                return;
            }
            const stamp = STAMP.exec(line);
            if (!stamp) return;
            const t = Date.parse(stamp[0]);
            if (!Number.isFinite(t)) return;

            if (line.includes('VIctory pulse ')) {
                const pulse = parsePulse(line, t);
                if (pulse) this.pulse = pulse;
                return;
            }
            const phase = /A\/B phase \d+ bits (\d+)\b/.exec(line);
            if (phase) {
                // ab.rs prints the completed phase's mask, before changing it.
                for (const row of this.rows) {
                    if (row.t > this._phaseEnd && row.t <= t) row.ab = number(phase[1]);
                }
                this._phaseEnd = Math.max(this._phaseEnd, t);
                return;
            }
            if (line.includes('ms/frame')) {
                const row = summary(line, t, this.rows[this.rows.length - 1], this._failed?.size ?? null);
                if (!row) return;
                this.rows.push(row);
                if (this.rows.length > MAX_ROWS) this.rows.shift();
                this._nearest.set(row, Object.create(null));
                if (row.n !== null) this._nearest.get(row).n = 0;
                for (const sample of this._recent) this._attach(row, sample);
                return;
            }
            const fields = telemetry(line);
            if (!fields) return;
            if (fields.fills !== undefined && fields.fills !== null) {
                // Some builds log the counter twice back-to-back. The
                // second swap reads zero even when the first was nonzero.
                if (fields.fills === 0 && this._lastFill !== null && Math.abs(t - this._lastFill) < 50) return;
                this._lastFill = t;
            }
            const sample = { t, fields };
            this._recent.push(sample);
            if (this._recent.length > 64) this._recent.shift();
            // Reports normally arrive five seconds apart. Also handle a
            // timestamp preceding a summary although the line arrived later.
            for (let i = this.rows.length - 1; i >= 0; --i) {
                const row = this.rows[i];
                if (t - row.t >= WINDOW_MS) break;
                this._attach(row, sample);
            }
        }

        _attach(row, sample) {
            const delta = Math.abs(row.t - sample.t);
            if (delta >= WINDOW_MS) return;
            const nearest = this._nearest.get(row);
            for (const [key, value] of Object.entries(sample.fields)) {
                if (key === 'prepIdle' || value === null || delta >= (nearest[key] ?? Infinity)) continue;
                nearest[key] = delta;
                row[key] = value;
                if (key === 'n') row.rate = rate(value, row.dt);
                if (key === 'idle') {
                    // Take both parts from the clock report which won for the total.
                    row.prepIdle = sample.fields.prepIdle ?? null;
                    row.titleIdle = row.prepIdle === null ? null : Math.round(10 * (row.idle - row.prepIdle)) / 10;
                }
            }
            if (sample.fields.texSlots !== undefined) {
                row.texDuePct = row.texSlots > 0 ? 100 * row.texDue / row.texSlots : null;
            }
            if (sample.fields.aliasCopies !== undefined) {
                row.aliasDirectPct = row.aliasCopies > 0 ? 100 * row.aliasDirect / row.aliasCopies : null;
            }
        }
    };
})();
