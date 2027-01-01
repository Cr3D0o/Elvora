// SPDX-License-Identifier: GPL-3.0-or-later
// node --test parser.test.js dashboard.test.js
const { test } = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');
function dashboard(){
  const nodes = new Map();
  function element() {
    return {value:'',innerHTML:'',textContent:'',style:{},classList:{toggle(){}},
      replaceChildren(...items){this.value=items[0]?.value??''},append() {},setAttribute() {}};
  }
  const context = vm.createContext({
    TextDecoder,TextEncoder,atob,setInterval(){},setTimeout,Option:class{constructor(label,value){this.value=value}},
    location:{protocol:'file:',pathname:'/test/index.html'},
    document:{createElement:element,getElementById(id){if(!nodes.has(id))nodes.set(id,element());return nodes.get(id)}}
  });
  context.window=context;
  for(const file of ['parser.js','dashboard.js']){
    vm.runInContext(fs.readFileSync(path.join(__dirname,file),'utf8'),context,{filename:file});
  }
  return {nodes,run:code=>vm.runInContext(code,context),context};
}
test('command strip separates measured time from call share and hides missing counters',()=>{
  const {run,nodes}=dashboard();
  assert.equal(run("commandLanes({}).length"),0);
  run("source={rows:[{directCS:120,indirectCS:30,indirectRecorded:200,indirectSkipped:50,indirectPct:80,timedTotal:52,timedIndirect:26,checked:12500,fetched:125,fetchedPct:1,fetchWait:4.6,t:5000}]};render()");
  assert.equal(nodes.get('commandStrip').hidden,false);
  assert.equal(run("JSON.stringify(commandLanes(source.rows[0]).map(l=>l.value))"),'[80,20,50,1]');
  assert.match(nodes.get('commandStrip').innerHTML,/150 llamadas/);
  run("source={rows:[]};render()");
  assert.equal(nodes.get('commandStrip').hidden,true);
});

test('reports show the intentional share and preserve unexpected omissions per frame',()=>{
  const {run}=dashboard();
  assert.equal(run("commandLanes({dropProfile:10}).length"),0);
  assert.equal(run("commandLanes({dropProfile:98,dropCompiling:1,dropOther:1,profilePct:98})[0].value"),98);
  assert.equal(run("commandLanes({dropProfile:0,dropCompiling:0,dropOther:0,profilePct:null})[0].headline"),'Sin omisiones');
});
test('texture pressure shows interval activity even when no fixed quota is enabled',()=>{
  const {run,nodes}=dashboard();
  run("source={rows:[{texMiB:630,texLimit:600,texFull:5,texRemade:2,texDue:36,texSlots:150,texAge:8,t:5000}]};render()");
  const html=nodes.get('commandStrip').innerHTML;
  assert.match(html,/630 \/ 600 MiB/);
  assert.match(html,/5 pasadas sin espacio/);
  assert.match(html,/36 de 150/);
  assert.equal(run("JSON.stringify(commandLanes(source.rows[0]).map(l=>l.value))"),'[105,24]');
  assert.equal(run("commandLanes({texMiB:550,texLimit:null})[0].value"),null);
  assert.equal(run("commandLanes({texMiB:550,texLimit:null})[0].headline"),'550 MiB');
});

test('public profile pairs stationary runs and keeps its separate route',()=>{
  const {nodes,run}=dashboard();
  const d=run('distribution(source.rows)');
  assert.equal(d.total,49);assert.equal(d.count,4042);assert.equal(d.samples,4042);
  assert.equal(d.within,86);assert.equal(d.mean.toFixed(2),'16.02');
  assert.equal(run('distribution(ref).count'),3897);
  assert.equal(run('source.rows.filter(r=>deviceAt(r.t,true)?.gpuTotal===4096).length'),49);
  assert.match(nodes.get('tiles').innerHTML,/VRAM del motor/);
  run("reset('blank','file')");
  assert.equal(run('ref.length'),0);
  const pick=nodes.get('preset');pick.value='crossing';pick.onchange();
  assert.equal(run('distribution(source.rows).count'),1743);
  assert.equal(run('ref.length'),0);
  assert.equal(run('source.rows.length'),30);
});
test('the v14 comparison retains two measured runs and a synchronized GPU sample per interval',()=>{
  const {nodes,run}=dashboard();
  const pick=nodes.get('preset');pick.value='latest';pick.onchange();
  const d=run('distribution(source.rows)');
  assert.equal(d.total,49);assert.equal(d.count,3897);assert.equal(d.samples,3897);
  assert.equal(d.within,36);assert.equal(d.met,0);assert.equal(d.mean.toFixed(2),'15.41');
  assert.equal(run('distribution(ref).count'),3951);
  assert.equal(run('nvHistory.length'),49);
  assert.ok(run('source.rows.every(r=>deviceAt(r.t,true)?.gpuTotal===4096)'));
  assert.match(nodes.get('tiles').innerHTML,/VRAM total · NVIDIA/);
  assert.match(nodes.get('costBars').innerHTML,/Espera de lectura/);
  assert.doesNotMatch(nodes.get('tiles').innerHTML,/NaN|undefined|Infinity|— %/);
  run("choose(7);reset('blank','file')");
  assert.equal(run('ref.length'),0);
  assert.equal(run('nvHistory.length'),0);
  assert.equal(run('deviceAt(null)'),null);
});
test('wrapped NVIDIA memory is missing and a real DXGI overrun remains visible',()=>{
  const {run}=dashboard();
  run('nvHistory=[{t:120,clock:1912,temp:67,gpuUsed:17592181854079,gpuTotal:4096}]');
  assert.equal(run('deviceAt(120,true).gpuUsed'),null);
  assert.equal(run('deviceAt(120,true).clock'),1912);
  assert.equal(run('memoryCard({},nvHistory[0]).ratio'),null);
  assert.equal(run('memoryCard({own:3751,budget:3367},nvHistory[0]).hint.includes("384 MiB sobre el presupuesto")'),true);
  assert.equal(run('memoryCard({own:3751,budget:3367},null).ratio>100'),true);
  assert.equal(run('deviceMemory({gpuUsed:-1,gpuTotal:4096})'),null);
  assert.equal(run('deviceMemory({gpuUsed:0,gpuTotal:4096})'),0);
  assert.equal(run('deviceMemory({gpuUsed:4096,gpuTotal:4096})'),4096);
});
test('engine budgets and device totals are not mixed or extrapolated',()=>{
  const {run}=dashboard();
  const own=run('memoryCard({own:2700,budget:3000},{gpuUsed:3600,gpuTotal:4096})');
  assert.equal(own.ratio,90);
  assert.equal(own.title,'VRAM del motor');
  assert.equal(run('memoryCard({own:0,budget:3000},null).ratio'),0);
  assert.equal(run('memoryCard({own:500,budget:0},null).ratio'),null);
  assert.equal(run('memoryCard({budget:3500},{gpuUsed:900}).ratio'),null);
  assert.equal(run('memoryCard({budget:3500},{gpuUsed:1024,gpuTotal:4096}).ratio'),25);
  assert.equal(run('memoryCard({},null).hint'),'Sin lectura disponible');
  assert.equal(run('tasksFor({wait:0,fetchWait:4})[4][0]'),'wait');
  assert.equal(run('tasksFor({fetchWait:4})[4][0]'),'fetchWait');
});
test('v8 example has the two 44-report series with a selectable time and goal',()=>{
  const {nodes,run}=dashboard();
  nodes.get('preset').value='pair';nodes.get('preset').onchange();
  assert.equal(run('source.rows.length'),44);
  assert.equal(run('ref.length'),44);
  assert.match(nodes.get('trend').innerHTML,/stroke-dasharray/);
  assert.doesNotMatch(nodes.get('details').innerHTML,/NaN|undefined|Infinity/);
  nodes.get('target').onchange({target:{value:'25'}});
  assert.equal(run('target'),25);
  for(let i=0;i<44;i++){
    run('choose('+i+')');
    assert.equal(+nodes.get('cursor').value,i);
  }
  nodes.get('pin').onclick();assert.equal(run('ref.length'),44);
  nodes.get('clear').onclick();assert.equal(run('ref.length'),0);
});
test('narrow plots keep the cursor aligned with both edges and the midpoint',()=>{
  const {nodes,run}=dashboard();
  const trend=nodes.get('trend');
  for(const w of [276,360,700,1500]){
    trend.clientWidth=w;
    const width=run('render();chartWidth()');
    const start=23+w*58/width,stop=23+w*(width-17)/width;
    trend.getBoundingClientRect=()=>({left:23,width:w,height:w*222/width});
    for(const [clientX,index] of [[start,0],[(start+stop)/2,24],[stop,48]]){
      trend.onclick({clientX});
      assert.equal(+nodes.get('cursor').value,index);
    }
  }
});
test('sliding snapshots deduplicate overlapping bytes and reset cleanly on rotation',()=>{
  const {run,context,nodes}=dashboard();
  const a='2026-12-14T15:03:05.000000Z  INFO host: VIctory pulse frames=14 elapsed_us=1000000 fps=14.00 ms=71.43 prep=44.1\n';
  const b='2026-12-14T15:03:05.000000Z  INFO host: 14.0 fps, 71.4 ms/frame (44.1 preparing: copies 4.0 ms 2 MB, textures 3.2 ms 4 MB) 3 draws/frame\n';
  const send=(seq,txt,from=0,reset=false)=>context.victoryFeed({t:Date.now(),seq,b64:Buffer.from(txt).toString('base64'),from,end:from+Buffer.byteLength(txt),reset,encoding:'utf-8',nv:null});
  run("feed=reader();reset('test','feed',feed.reader)");
  send(1,a+b.slice(0,47));send(2,b,a.length);send(3,b,a.length);
  assert.equal(run('source.rows.length'),1);
  assert.equal(run('source.pulse.rate'),14);
  assert.match(nodes.get('tiles').innerHTML,/Pulso del motor/);
  send(4,b,0,true);assert.equal(run('source.rows.length'),1);
  assert.equal(run('source.pulse'),null);
});
test('UTF-16 split, a missed feed packet, and an untrusted label',()=>{
  const {run,nodes}=dashboard();
  const s='2026-12-14T15:03:05.000000Z  INFO host: 15.0 fps, 66.7 ms/frame\n';
  const bytes=Buffer.from(s,'utf16le');
  run('feed=reader()');
  for(const [from,end] of [[0,19],[19,bytes.length]]){
    run("ingest(feed,new Uint8Array("+JSON.stringify([...bytes.subarray(from,end)])+"),"+from+","+end+",'utf-16le',false)");
  }
  assert.equal(run('feed.reader.rows.length'),1);
  run("ingest(feed,new TextEncoder().encode('lost\\n'+"+JSON.stringify(s)+"),500,"+(505+s.length)+",'utf-8',false)");
  assert.equal(run('feed.reader.rows.length'),1);
  run("reset('<img onerror=1>','file',feed.reader)");
  assert.equal(nodes.get('series').textContent,'<img onerror=1>');
  assert.equal(nodes.get('series').innerHTML,'');
});
test('the v9 route and boat use the recorded frame counts, weighting and worst report',()=>{
  const {nodes,run}=dashboard();
  for(const [id,count,total,mean] of [['route',1813,30,11.48355],['boat',2357,30,15.18699],['full',4170,60,13.31942]]){
    const pick=nodes.get('preset');pick.value=id;pick.onchange();
    const s=run('distribution(source.rows)');
    assert.equal(s.total,total);assert.equal(s.count,count);
    assert.ok(Math.abs(s.mean-mean)<0.00001);
    assert.equal(s.met,0);assert.equal(run('ref.length'),id==='route'?30:0);
    nodes.get('worst').onclick();
    assert.equal(+nodes.get('cursor').value,s.worst);
    nodes.get('latest').onclick();assert.equal(run('cursor'),null);
    assert.doesNotMatch(nodes.get('stats').innerHTML,/NaN|undefined|Infinity/);
  }
});
test('missing intervals and independently sampled NVIDIA counters remain distinct',()=>{
  const {run}=dashboard();
  const s=run('distribution([{rate:10,dt:1,n:10},{rate:20,dt:4,n:80},{ms:30},{}])');
  assert.equal(s.mean,18);assert.equal(s.p90,100);assert.equal(s.median,50);
  assert.equal(s.met,1);assert.equal(s.total,2);
  run('mode="feed";gpu={t:9000};nvHistory=[{t:3000},{t:7000},gpu]');
  assert.equal(run('deviceAt(500).t'),9000);
  assert.equal(run('deviceAt(500,true).t'),3000);
  assert.equal(run('deviceAt(499,true)'),null);
  assert.equal(run('deviceAt(5400,true).t'),7000);
  assert.equal(run("reset('blank','file');snapshot()"),undefined);
  assert.equal(run('nvHistory.length'),0);
});
test('the three batch meters have separate denominators and no inferred zero',()=>{
  const {run}=dashboard();
  const lanes=run('commandLanes({meshCalls:40,meshAppended:60,meshReduced:60,clamps:80,reusedClamp:10,hashJoined:20,hashPasses:60})');
  assert.deepEqual(Array.from(lanes,l=>l.value),[60,25,12.5]);
  assert.equal(run('commandLanes({meshAppended:60,hashPasses:60,reusedClamp:33}).length'),0);
  assert.equal(run('commandLanes({meshCalls:60,meshAppended:0,meshReduced:0})[0].value'),0);
  assert.equal(run('commandLanes({reusedClamp:9,clamps:8}).length'),0);
});

test('idle time and direct copies keep their own denominators in the panel',()=>{
  const {run}=dashboard();
  const lanes=run('commandLanes({idle:5,prepIdle:4,titleIdle:1,aliasCopies:160,aliasDirect:140,aliasDirectPct:87.5,aliasStaged:2})');
  assert.equal(lanes.length,2);
  assert.equal(lanes[0].value,87.5);
  assert.equal(lanes[1].value,80);
  assert.equal(run('commandLanes({idle:5,prepIdle:null,titleIdle:null}).length'),0);
});

test('the fixed frame budget counts actual frames, independently of the selected goal',()=>{
  const {nodes,run}=dashboard();
  const d=run("distribution([{frameSamples:20,within50:13},{frameSamples:80,within50:72},{rate:10,dt:5,n:50}])");
  assert.equal(d.at50,85);
  assert.equal(d.samples,100);
  assert.equal(d.met,0);
  run("reset('blank','file')");
  assert.equal(nodes.get('spacing').hidden,true);
  run("source={rows:[{frameSamples:5,within50:2,at50:40,frameP90:79.99,frameMax:100,rate:14,t:5000}]};target=10;render()");
  assert.equal(nodes.get('spacing').hidden,false);
  assert.match(nodes.get('spacing').innerHTML,/40,0 %/);
});
