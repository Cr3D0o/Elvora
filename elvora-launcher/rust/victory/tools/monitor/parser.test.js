// node --test tools/monitor/parser.test.js
'use strict';
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
require('./parser.js');
const Parser = globalThis.VictoryParser;
const start = Date.parse('2026-12-14T15:58:50.000Z');
function log(ms, body) {
    return new Date(start + ms).toISOString() + '  INFO victory_gpu::host: ' + body + '\r\n';
}
const summary = '16.2 fps, 61.8 ms/frame (47.3 preparing: copies 14.3 ms 47.1 MB, textures 3.6 ms 22.3 MB; 2.8 on the GPU; 11.3 copying back 4.9 MB), 3529 draws/frame, dropped 104 without a host pipeline (0 being made) and 499 indirect; heap buffers 1.0 passes 2.0 ms';
const clock = "the card's clock per frame: nothing of ours queued 1.7 ms (the card about 97% busy by this count), 1.6 ms of that while the submitting thread was working (the card idle behind us), the rest while the title had not submitted; the submitting thread stood waiting for the card 2.8 ms";
const prep = "preparing per frame, the submitting thread: 7.0 ms asking the write watch (0.6 of them finding what to ask), 2.9 putting the title's bytes under flights' writes, 22.9 in the lists' steps (refreshes 11.2 in 48 flushes of 5167, 4385 of them known to copy nothing), 2.7 snapshots; at the end 4.3 waiting for the heaps' records";
const record = 'recording per frame (83 frames): 27769 list calls 162.3 ms (all recording threads); 0.0 ms waiting for pipelines; dynamic slots: 8996 tables asked; 30.8 MB compared back; sparse reads 0.0 ms; guards 6.5 ms; 0.0 MB copied whole';
const mem = "video memory as the system counts it, with the memory line: the card's own: budget 3367 MB, in use 3123 MB, 1782 MB could still be reserved, 0 MB reserved; the PC's shared with the card: budget 11428 MB, in use 4677 MB";
const scan = "shader writes looked for on the CPU per frame: 0.3 MB compared in 2 ranges of windows outside buffers (0.1 MB snapshotted), 29.4 MB in 397 ranges of title buffers' copies (25.3 MB snapshotted)";
const fills = 'steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS=1): 2.25 fills, 0.00 buffer copies, 0.1 KB; 0.00 submissions refused and waited';
const pulse = 'VIctory pulse frames=16 elapsed_us=1010833 fps=15.828 ms=63.177 prep=48.20 copy=16.22 tex=5.47 gpu_wait=0.15 back=11.00 draws=3400 dropped=88 indirect=490';
const fail = 'shader does not translate; its pipelines\' draws are dropped stage="compute" hash=02384a60fda6f2d0 error=unsupported';

test('mesh groups require paired counts, preserve zero, and never leak to another interval', () => {
    const p = new Parser();
    const count = (calls, extra) => 'mesh runs per frame: '+calls+' ExecuteIndirect calls, '+extra+' further bounded records appended';
    p.push(log(0,count('100.00','25.00')) + log(10,summary) +
        log(19,'VICTORY_CARD_HASH_BATCH: 67.5 fewer pre-submission dispatches per frame'));
    assert.equal(p.rows[0].meshReduced,20);
    assert.equal(p.rows[0].hashJoined,67.5);
    p.push(log(5000,summary) + log(5021,count(407.5,0)));
    assert.equal(p.rows[1].meshCalls,407.5);
    assert.equal(p.rows[1].meshReduced,0);
    assert.equal(p.rows[1].hashJoined,undefined);
    p.push(log(10000,summary) + log(10001,count(0,4)) + log(10002,count('1..2',3)) +
        log(10003,count(2,'-33')) + log(10004,count(3,'NaN')) + log(11999,count(30,10)));
    assert.equal(p.rows[2].meshReduced,undefined);
    assert.equal(p.rows[0].meshAppended,25);
});

test('script loads without Node globals and consumes partial ANSI and CRLF one character at a time', () => {
    const browser = {};
    vm.runInNewContext(fs.readFileSync(require.resolve('./parser.js'), 'utf8'), browser);
    const p = new browser.VictoryParser();
    const text = '\x1b[2m' + log(0, summary).replace('Z', '000Z\x1b[0m').replace('fps', '\x1b[32mfps\x1b[0m');
    for (const ch of text.slice(0, -1)) p.push(ch);
    assert.equal(p.rows.length, 0);
    p.push('\n');
    assert.equal(p.rows.length, 1);
    assert.equal(p.rows[0].t, start);
    assert.equal(p.rows[0].fps, 16.2);
    assert.equal(p.rows[0].rate, null);
});

test('GPU memory work remains distinct from CPU scans, waits, and queue estimates', () => {
    const p = new Parser().push(
        log(4994, "the card's own stamps per frame: 38.0 submissions, working 54.1 ms, idle between them 6.8 ms, the longest 12.8 ms") +
        log(4997, "our passes over copies in the card's memory per frame: 253 hash passes over 448 pieces after ranges were sent up (VICTORY_CARD_REHASH_RUNS=1 joins them: now on), 67 compare passes") +
        log(4999, "host copies in the card's memory: 75 copies 713 MB, their bytes from before 0 MB; per frame: 29.1 MB sent up in 6863 ranges, 12318 pieces compared on the card, 145 of them fetched (8.8 MB) with 12.7 more waits for the card (5.5 ms)") +
        log(5000, summary) + log(5003, clock) + log(5006, scan));
    const r = p.rows[0];
    assert.deepEqual([r.hashPasses,r.hashPieces,r.comparePasses],[253,448,67]);
    assert.deepEqual([r.checked,r.fetched,r.uploadMB,r.readbackMB,r.fetchWait],[12318,145,29.1,8.8,5.5]);
    assert.equal(r.fetchedPct,100 * 145 / 12318);
    assert.deepEqual([r.cardWork,r.cardGap,r.idle,r.gpuWait,r.scanMB],[54.1,6.8,1.7,2.8,29.7]);
    p.push(log(9999, "host copies in the card's memory: 0 pieces compared on the card, 0 of them fetched (0 MB)") + log(10000, summary));
    assert.equal(p.rows[1].checked,0);
    assert.equal(p.rows[1].fetchedPct,undefined);
    assert.equal(p.rows[1].cardWork,undefined);
});

test('GPU timings, recorded calls and empty records have independent denominators', () => {
    const commands = summary + ' interval_frames=80 interval_us=5100000 direct_cs=800 indirect_cs=160 indirect_graphics=640 skipped_indirect=200';
    const p = new Parser().push(log(4998, "indirect mesh dispatches: the largest group count asked for 2727 (run: at most 65535), 34181 groups asked per frame; 0.00 indirect records a frame ran empty for want of their list's budget") +
        log(5000, commands) + log(5003, "waits for every earlier shader write, per frame: 829 for the title's barrier groups, 0 for its barriers on buffers; 168 indirect commands bounded; barrier experiment 0; reused global UAV waits per frame (VICTORY_REUSE_UAV_WAIT): title 35.00, batch 2.00") +
        log(5006, "GPU timing coverage per frame (annotated commands in collected lists): 5235.8 measured, 1.0 overwritten by list reuse, 2.0 beyond query capacity, 3.0 unavailable") +
        log(5007, "the card's time by command (timing run), all 1080 kinds together: 51.2 ms a frame; by first word: indirect 27.2 ms in 3415, dispatch 19.1 ms in 1158, clamp 0.7 ms in 182, alias 1.5 ms in 80"));
    const r=p.rows[0];
    assert.deepEqual([r.directCS,r.indirectCS,r.indirectGraphics,r.indirectRecorded,r.indirectSkipped,r.indirectPct],[10,2,8,10,2.5,80]);
    assert.deepEqual([r.indirect,r.requestedGroups,r.emptied,r.groupWaits,r.clamps,r.reusedWait,r.reusedClamp],[499,34181,0,829,168,35,2]);
    assert.deepEqual([r.timedTotal,r.timedIndirect,r.timedCompute,r.timedClamp,r.timedAlias],[51.2,27.2,19.1,0.7,1.5]);
    assert.deepEqual([r.timedCalls,r.overwritten,r.overCapacity,r.unavailable],[5235.8,1,2,3]);
    p.push(log(10000,commands.replace(/(\w+_cs|indirect_graphics|skipped_indirect)=\d+/g,'$1=0')));
    assert.equal(p.rows[1].indirectPct,null);
    assert.equal(p.rows[1].timedTotal,undefined);
    p.push(log(15000,summary));
    assert.equal(p.rows[2].indirectRecorded,undefined);
});

test('full row, closest per metric, duplicate fills and last-row updates', () => {
    const p = new Parser();
    p.push(log(0, summary) + log(100, fail) + log(4010, clock.replace('97%', '2%')) +
        log(4990, prep) + log(4991, fills) + log(4992, fills.replace('2.25', '0.00')) +
        log(4995, scan) + log(5000, summary));
    const row = p.rows[1];
    assert.equal(row.busy, 2);
    assert.equal(row.rate, null);
    p.push(log(5004, clock) + log(5005, record) + log(5018, mem) +
        log(6010, prep.replace('4.3', '8.0')) + log(6011, clock.replace('97%', '1%')));
    assert.deepEqual(row, {
        t: start + 5000, fps: 16.2, ms: 61.8, prep: 47.3, copy: 14.3, tex: 3.6,
        gpu: 2.8, back: 11.3, draw: 3529, dropped: 104, pending: 0, indirect: 499,
        n: 83, dt: 5, rate: 83 / 5, wait: 0, own: 3123, budget: 3367, shared: 4677,
        frameSamples: null, within50: null, at50: null, frameP90: null, frameMax: null,
        busy: 97, idle: 1.7, prepIdle: 1.6, titleIdle: 0.1, gpuWait: 2.8, heapWait: 4.3, refresh: 11.2,
        scanMB: 29.7, guard: 6.5, fills: 2.25, shaderFails: 1, ab: null,
    });
});

test('no diagnostics, expired measurements and zero-duration intervals do not fabricate FPS', () => {
    const p = new Parser().push(log(0, clock) + log(1500, summary) + log(3000, record));
    const row = p.rows[0];
    for (const key of ['n','rate','dt','wait','guard','own','budget','shared','busy','idle','gpuWait','fills','ab']) {
        assert.equal(row[key], null, key);
    }
    p.push(log(8000, summary) + log(8000, summary) + log(8002, record));
    assert.equal(p.rows[2].n, 83);
    assert.equal(p.rows[2].dt, null);
    assert.equal(p.rows[2].rate, null);
});

test('A/B reports describe the phase just closed, failures are distinct hashes over the fragment', () => {
    const p = new Parser();
    p.push(log(5, fail) + log(8, fail.toUpperCase()) + log(5000, summary) +
        log(6000, 'A/B phase 0 bits 0 on []: 60 frames, mean 80.0 ms') +
        log(7000, 'first bind hash=aaaaaaaaaaaaaaaa') +
        log(7010, 'shader: does not translate, its pipelines\' draws are dropped hash=aaaaaaaaaaaaaaaa') +
        log(10000, summary) + log(12000, 'A/B phase 1 bits 1 on [VICTORY_RELAY_EACH]: 73 frames') +
        log(15000, summary));
    assert.deepEqual(p.rows.map(r => r.ab), [0, 1, null]);
    assert.deepEqual(p.rows.map(r => r.shaderFails), [1, 2, 2]);
});

test('Larp frame line, optional ms units and short memory format', () => {
    const p = new Parser().push(log(0, '15.0 fps, 66.7 ms/frame (40.0 ms preparing: copies 4.2 ms 0.1 MB; 3.0 ms on the GPU; 8.7 ms copying back 0.0 MB), 2143 draws/frame; dropped per frame: 11 without a host pipeline (2 being made), 10 indirect executions; the card about 78% busy').replace('victory_gpu', 'larp_gpu') +
        log(1, "card memory, the system's count: the card's own in use 3242 MB of a budget of 3500 MB, the PC's shared with the card in use 4826 MB of 11200 MB"));
    const r = p.rows[0];
    assert.deepEqual([r.prep,r.copy,r.tex,r.gpu,r.back,r.draw,r.dropped,r.pending,r.indirect,r.busy,r.own,r.budget,r.shared],
        [40,4.2,null,3,8.7,2143,11,2,10,78,3242,3500,4826]);
});

test('pulse has its own clock, never changes summary intervals or rows', () => {
    const p = new Parser();
    assert.equal(p.pulse, null);
    p.push(log(0, summary) + log(1000, pulse));
    assert.deepEqual(p.pulse, {
        t: start + 1000, fps: 15.828, ms: 63.177, prep: 48.20, copy: 16.22, tex: 5.47,
        gpuWait: 0.15, back: 11.00, draw: 3400, dropped: 88, indirect: 490,
        n: 16, dt: 1.010833, rate: 16 / 1.010833,
    });
    p.push(log(2000, pulse.replace('1010833', '0')) + log(5000, summary));
    assert.equal(p.pulse.rate, null);
    assert.equal(p.rows.length, 2);
    assert.equal(p.rows[1].dt, 5);
    assert.equal(p.rows[1].n, null);
});

test('omission ratios use only classified reports from complete present windows', () => {
    const p = new Parser();
    const window = summary + ' interval_frames=70 interval_us=5000000';
    const counts = ' omitted_profile=40390 omitted_wait=35 omitted_other=70';
    p.push(log(0, window + counts) + log(5000, summary + counts));
    const [a, b] = p.rows;
    assert.deepEqual([a.dropProfile, a.dropCompiling, a.dropOther], [577, 0.5, 1]);
    assert.equal(a.profilePct, 100 * 40390 / 40495);
    assert.equal(b.dropOther, undefined);
    p.push(log(10000, window + ' omitted_profile=0 omitted_wait=0 omitted_other=0'));
    assert.equal(p.rows[2].profilePct, null);
    assert.equal(p.rows[2].dropOther, 0);
    p.push(log(15000, window + ' omitted_profile=1 omitted_other=0'));
    assert.equal(p.rows[3].profilePct, undefined);
    p.push(log(20000, window + counts.replace('40390','9007199254740991')));
    assert.equal(p.rows[4].dropOther, undefined);
});
test('texture budget and queue are distinct from the DXGI budget and per-frame counts', () => {
    const p = new Parser();
    const queue = 'textures picked by index, the queue: 150 slots, 36 of them due (the oldest written 8 frames ago), 12 waiting for their memory, 3 uploaded in part';
    const fields = ' tex_bytes=660602880 tex_full=43 tex_released=29 tex_remade=3';
    p.push(log(0, queue) + log(1, summary + fields + ' tex_limit=629145600') + log(5, mem));
    let [a] = p.rows;
    assert.deepEqual([a.texMiB,a.texLimit,a.texPct,a.texFull,a.texReleased,a.texRemade],[630,600,105,43,29,3]);
    assert.deepEqual([a.texSlots,a.texDue,a.texDuePct,a.texAge,a.texAway],[150,36,24,8,12]);
    assert.equal(a.budget,3367);
    p.push(log(5000, summary + fields) + log(5010, queue.replace('150 slots','0 slots')));
    assert.equal(p.rows[1].texLimit,null);
    assert.equal(p.rows[1].texPct,null);
    assert.equal(p.rows[1].texSlots,undefined);
    p.push(log(10000, summary + fields + ' tex_limit=0') + log(10040, queue.replace('150 slots, 36','0 slots, 0')));
    assert.equal(p.rows[2].texLimit,0);
    assert.equal(p.rows[2].texPct,null);
    assert.equal(p.rows[2].texDuePct,null);
    p.push(log(15000, summary) + log(15001, queue));
    assert.equal(p.rows[3].texMiB,undefined);
    assert.equal(p.rows[3].texDue,36);
});

test('exact host window and real frame spacing are usable with no copystat lines', () => {
    const p = new Parser();
    const window = ' interval_frames=100 interval_us=5125000';
    const times = ' frame_samples=99 within_50ms=72 p90_us=62005 max_us=127005';
    p.push(log(0, summary + window + times) + log(3, record));
    const r = p.rows[0];
    assert.equal(r.n, 100);
    assert.equal(r.dt, 5.125);
    assert.equal(r.rate, 100 / 5.125);
    assert.deepEqual([r.frameP90,r.frameMax,r.frameSamples,r.within50,r.at50], [62.005,127.005,99,72,7200/99]);
    // Missing updates should not make the later sample half as fast.
    p.push(log(11000, summary + window));
    assert.equal(p.rows[1].rate, r.rate);
    assert.equal(p.rows[1].frameMax, null);
    p.push(log(17000, summary + window + times.replace('72', '102')));
    assert.equal(p.rows[2].at50, null);
});

test('direct alias copies use only copies as denominator and keep staged MiB distinct', () => {
    const p = new Parser();
    const stats = 'texture aliases per frame: 80.00 copies, 70.00 direct, 3.94 MiB staged, 640.10 reused, 2.00 skips after a source read, 10.00 extra refreshes';
    p.push(log(0,summary)+log(1,stats)+log(5000,summary));
    assert.equal(p.rows[0].aliasDirectPct,87.5);
    assert.equal(p.rows[0].aliasReused,640.1);
    assert.equal(p.rows[0].aliasStaged,3.94);
    assert.equal(p.rows[0].aliasRefresh,10);
    p.push(log(5001,stats.replace('70.00','90.00'))+log(5002,stats.replace('3.94','3..4')));
    assert.equal(p.rows[1].aliasDirect,undefined);
    p.push(log(5010,stats));
    assert.equal(p.rows[1].aliasDirectPct,87.5);
    p.push(log(5003,stats.replace('80.00','0').replace('70.00','0').replace('10.00','0')));
    assert.equal(p.rows[1].aliasCopies,0);
    assert.equal(p.rows[1].aliasDirectPct,null);
});

test('split an idle interval only from the same clock report', () => {
    const p = new Parser();
    const a = "the card's clock per frame: nothing of ours queued 4.5 ms (the card about 93% busy by this count)";
    const b = a + ', 4.2 ms of that while the submitting thread was working';
    p.push(log(0,summary) + log(80,b));
    assert.equal(p.rows[0].prepIdle,4.2);
    assert.equal(p.rows[0].titleIdle,0.3);
    p.push(log(30,a) + log(50,b) + log(100,b));
    assert.equal(p.rows[0].prepIdle,null);
    assert.equal(p.rows[0].titleIdle,null);
    p.push(log(10,b.replace('4.2','9.3')));
    assert.equal(p.rows[0].prepIdle,null);
    p.push(log(1,'after a present 1.1 ms until the first list call and 2.5 ms until the first submission'));
    assert.equal(p.rows[0].first,1.1);
    assert.equal(p.rows[0].firstSubmit,2.5);
});

test('rolling limit, malformed or oversize lines, arbitrary chunk boundaries', () => {
    const p = new Parser();
    p.push('x'.repeat(65536)).push(log(0, summary));
    p.push('bad timestamp ' + summary + '\n');
    assert.equal(p.rows.length, 0);
    for (let i = 0; i <= 180; ++i) {
        const text = log(i * 5000, summary) + log(i * 5000 + 1, record);
        for (let j = 0; j < text.length; j += 37) p.push(text.slice(j,j+37));
    }
    assert.equal(p.rows.length, 180);
    assert.equal(p.rows[0].t, start + 5000);
    assert.equal(p.rows[0].dt, 5);
    assert.equal(p.rows[179].rate, 83 / 5);
});
