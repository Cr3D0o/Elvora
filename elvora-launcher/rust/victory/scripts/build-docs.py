import csv, os, math, glob, json
from xml.sax.saxutils import escape
ROOT=os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
os.chdir(ROOT)
PS=json.load(open('docs/data/project_stats.json'))
PART=str(PS['latest_part'])
OUT='docs/images'
os.makedirs(OUT, exist_ok=True)
FONT="ui-sans-serif,-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif"
MONO="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace"
BG='#080f1c'; CARD='#0f1a2d'; PANEL='#0c1626'; BORDER='#22304a'; TEXT='#e6edf7'; MUTED='#93a4bd'; GRID='#1c2a42'
CYAN='#22d3ee'; GREEN='#34d399'; AMBER='#fbbf24'; ORANGE='#fb923c'; RED='#f87171'; BLUE='#60a5fa'; PURPLE='#a78bfa'; SLATE='#64748b'

def esc(s): return escape(str(s))
def tw(s, size): return len(str(s))*0.56*size
def txt(x,y,s,size=12,fill=TEXT,weight='400',anchor='start',family=FONT,extra=''):
    return f'<text x="{x:.1f}" y="{y:.1f}" font-family="{family}" font-size="{size}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}" {extra}>{esc(s)}</text>'
def rect(x,y,w,h,fill=CARD,rx=12,stroke='none',sw=1,extra=''):
    return f'<rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" rx="{rx}" fill="{fill}" stroke="{stroke}" stroke-width="{sw}" {extra}/>'
def line(x1,y1,x2,y2,stroke=GRID,sw=1,dash='',extra=''):
    d=f' stroke-dasharray="{dash}"' if dash else ''
    return f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{stroke}" stroke-width="{sw}"{d} {extra}/>'
def poly(points,stroke,sw=2,fill='none',extra=''):
    p=' '.join(f'{x:.1f},{y:.1f}' for x,y in points)
    return f'<polyline points="{p}" fill="{fill}" stroke="{stroke}" stroke-width="{sw}" stroke-linejoin="round" stroke-linecap="round" {extra}/>'
def begin(w,h,title):
    return f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" role="img" aria-label="{esc(title)}">\n<title>{esc(title)}</title>\n'
def header(title,sub,w=1200):
    s='<defs><linearGradient id="top" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#0b182b"/><stop offset="1" stop-color="#0e2238"/></linearGradient></defs>'
    s+=rect(0,0,w,100,fill='url(#top)',rx=0,extra='')
    s+=line(0,100,w,100,BORDER,1)
    s+=txt(40,42,title,24,TEXT,'700')
    s+=txt(40,68,sub,12.5,MUTED)
    return s

# ---------------- badges ----------------
def badge(path,left,right,color,w=None):
    lw=tw(left,11)+18; rw=tw(right,11)+18
    width=int(w or (lw+rw)); h=28
    s=begin(width,h,f'{left}: {right}')+f'<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#2a3750"/><stop offset="1" stop-color="#162236"/></linearGradient></defs>'
    s+=f'<rect x="0.5" y="0.5" width="{width-1}" height="27" rx="6" fill="url(#g)" stroke="#3b4b66"/>'
    s+=f'<path d="M6.5 0.5 H{lw:.1f} V27.5 H6.5 A6 6 0 0 1 0.5 21.5 V6.5 A6 6 0 0 1 6.5 0.5 Z" fill="{color}"/>'
    s+=txt(lw/2,18,left,11,'#ffffff','600','middle')
    s+=txt(lw+(rw)/2,18,right,11,'#e6edf7','600','middle')
    s+='</svg>\n'
    open(path,'w').write(s)
badge(f'{OUT}/badge-version.svg','version',PS['version'],'#2563eb')
badge(f'{OUT}/badge-target.svg','target','20 FPS','#b45309')
badge(f'{OUT}/badge-license.svg','license','GPL-3.0-or-later','#047857')
badge(f'{OUT}/badge-platform.svg','platform','Windows x64 · D3D12','#475569')
badge(f'{OUT}/badge-tests.svg','Part 8 suites',f"{PS['part7_tests_passed']} passed",'#047857')
badge(f'{OUT}/badge-source.svg','source','bring your own game files','#7c3aed')

# ---------------- banner ----------------
W,H=1200,330
s=begin(W,H,'VIctory 4 GB — Xbox Series title on Windows x64')
s+='<defs>'
s+='<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#06101e"/><stop offset="0.6" stop-color="#0b1a2f"/><stop offset="1" stop-color="#102a3d"/></linearGradient>'
s+='<radialGradient id="glow1" cx="50%" cy="50%" r="50%"><stop offset="0" stop-color="#22d3ee" stop-opacity="0.22"/><stop offset="1" stop-color="#22d3ee" stop-opacity="0"/></radialGradient>'
s+='<radialGradient id="glow2" cx="50%" cy="50%" r="50%"><stop offset="0" stop-color="#34d399" stop-opacity="0.16"/><stop offset="1" stop-color="#34d399" stop-opacity="0"/></radialGradient>'
s+='</defs>'
s+=rect(0,0,W,H,'url(#bg)',0)
s+=f'<circle cx="1080" cy="40" r="250" fill="url(#glow1)"/><circle cx="560" cy="330" r="260" fill="url(#glow2)"/>'
for gx in range(0,1200,60):
    s+=line(gx,0,gx,H,'#ffffff',0.4,extra='opacity="0.035"')
for gy in range(0,H,60):
    s+=line(0,gy,W,gy,'#ffffff',0.4,extra='opacity="0.035"')
s+=rect(40,32,246,26,'#0e2a3e',13,stroke='#1d4ed8',sw=1)
s+=txt(58,49,f"ELVORA  ·  PART {PART}  ·  v{PS['version']}",11,CYAN,'700')
s+=f'<text x="40" y="109" font-family="{FONT}" font-size="60" font-weight="800" fill="{TEXT}">VIctory <tspan fill="{CYAN}">4 GB</tspan></text>'
s+=txt(42,139,'An Xbox Series title on Windows x64 · made for 4 GB laptops',17,'#cbd5e1','500')
s+=txt(42,168,'Direct3D 12  ·  Rust  ·  Wine / VIctory / vkd3d / Metal',13.5,MUTED)
s+=txt(42,208,'Open measurements. Adaptive memory. Safe GPU submission and recovery.',13.5,'#7dd3fc','500')
s+=txt(42,236,'Source only · bring your own game files · no publisher affiliation',11.5,MUTED)
# pills
pill_y=268
pills_b=[(f"{PS['rust_lines']:,} Rust lines",'#1d4ed8'),(f"{PS['workspace_packages']} Rust packages",'#0f766e'),(f"{PS['part7_tests_passed']} checks passed",'#047857'),('Source only · BYO files','#6d28d9')]
for i,(lab,col) in enumerate(pills_b):
    x=42+i*154
    s+=rect(x,pill_y,146,26,'#0f1f33',13,stroke='#29415e',sw=1)
    s+=txt(x+73,pill_y+17,lab,9.8,'#dbeafe','600','middle')
# stat cards
cards=[
 (f"{PS['target_fps']} FPS",'performance target · not reached',AMBER),
 (f"{PS['rtx3050_route_fps']:.2f} / {PS['rtx3050_boat_fps']:.2f}",'RTX 3050 · route / boat FPS',CYAN),
 (f"{PS['part7_gta_final_requests']:,} / {PS['part7_gta_final_failures']}",'Part 7 GTA VI · requests / failures',GREEN),
 (f"v{PS['version']}",f'Part {PART} · sync & crash recovery',PURPLE),
]
for i,(val,lab,col) in enumerate(cards):
    x=690+(i%2)*238; y=44+(i//2)*122; w=220; h=104
    s+=rect(x,y,w,h,'#0c1a2c',14,stroke='#243754',sw=1)
    s+=rect(x,y+18,4,h-36,col,2)
    s+=txt(x+20,y+49,val,25,TEXT,'800')
    s+=txt(x+20,y+75,lab,10.5,MUTED)
s+=txt(690,306,'Statistics from committed datasets in docs/data · charts in docs/images',10.5,MUTED)
s+='</svg>\n'
open(f'{OUT}/banner.svg','w').write(s)

# ---------------- architecture diagram ----------------
W,H=1200,640
s=begin(W,H,'Adaptive memory and command submission pipeline')
s+=header('Adaptive memory → synchronisation layer','Part 6 pressure → Part 7 planner → Part 8 sync tracker. Order, ownership, barriers and one fence stay unchanged.')
def box(x,y,w,h,fill=CARD,stroke=BORDER,rx=12): return rect(x,y,w,h,fill,rx,stroke,1)
def arrow(x1,y1,x2,y2,col='#486581'):
    if abs(y2-y1)<1:
        d=1 if x2>x1 else -1
        return line(x1,y1,x2,y2,col,2)+f'<path d="M{x2},{y2} l{-7*d},-5 v10 z" fill="{col}"/>'
    d=1 if y2>y1 else -1
    return line(x1,y1,x2,y2,col,2)+f'<path d="M{x2},{y2} l-5,{-7*d} h10 z" fill="{col}"/>'
# main boxes
bx=[(32,'1 · Title work','D3D12 command lists', ['draws · dispatches','copies · clears · indirect','optional prelude list','fences and barriers'],BLUE),
    (252,'2 · Host::submit','one submission lock',['runs + prelude → flat array','commands · resource refs','sync wait or late flight','title cuts preserved'],CYAN),
    (472,'3 · submit::plan','pressure-aware split',['limits: runs / lists /','commands / refs / est payload','cut at run / segment boundaries','prelude split; host list atomic'],GREEN),
    (712,'4 · Execute parts','same queue, in order',['ExecuteCommandLists(&part)','D3D12 → D3DMetal','one Metal 4 commit per call','no signal between parts'],AMBER),
    (938,'5 · One fence','completion and lifetime',['Signal after last part','event / wait or flight','settle · read-backs','Part 6 watermark reuse'],PURPLE)]
for x,step,title,items,col in bx:
    w=196; y=128; h=154
    s+=box(x,y,w,h)
    s+=rect(x,y,w,5,col,2)
    s+=txt(x+14,y+28,step,10.5,col,'700')
    s+=txt(x+14,y+49,title,15,TEXT,'700')
    for j,it in enumerate(items):
        s+=txt(x+14,y+74+j*20,'· '+it,10.8,MUTED)
for x1,x2 in [(228,248),(448,468),(668,708),(908,934)]:
    s+=arrow(x1+2,205,x2-4,205,'#5b7598')
# Part 6 box
s+=box(252,334,416,154,'#0c1a2c','#31506f')
s+=txt(268,358,'Part 6 · Adaptive memory policy',14,GREEN,'700')
s+=txt(268,376,'pressure state from card system count, accounting, RAM shortfall and commit',10,MUTED)
pol=[('NORMAL','16 lists · 4096 cmds · 256 KiB est',CYAN),('ELEVATED','8 lists · 2048 cmds · 128 KiB est',AMBER),('HIGH','4 lists · 1024 cmds · 64 KiB est',ORANGE),('CRITICAL','1 run · 2 lists · 512 cmds · 32 KiB est',RED)]
for i,(p,lim,col) in enumerate(pol):
    y=398+i*22
    s+=rect(268,y-12,56,17,'#0f2438',4,stroke=col,sw=0.8)
    s+=txt(296,y,p,9.3,col,'700','middle')
    s+=txt(334,y,lim,10.4,TEXT)
s+=arrow(500,332,560,286,'#5b7598')
s+=txt(512,316,'limits + 2/4 outstanding or reservation step-down',9.4,MUTED)
# lifetime box
s+=box(712,334,422,154,'#0c1a2c','#3b355f')
s+=txt(728,362,'Ownership and synchronisation guarantees',14,PURPLE,'700')
items=['Original command order and barriers; no reordering.',
 'HostList / Detached / Flight keep resources until one fence completes.',
 'Part 6 reclamation uses the existing submission watermark.',
 'Failed Signal, event registration or wait calls host::fail.',
 'CRITICAL late work drains prior flights before preparing.']
for i,it in enumerate(items):
    s+=txt(728,386+i*20,'· '+it,10.5,MUTED)
s+=arrow(1036,286,980,332,'#5b7598')
# invariants footer
s+=box(32,522,1120,86,'#0a1626','#243754')
s+=txt(50,548,'INVARIANTS KEPT BY EVERY SPLIT',10.5,CYAN,'700')
pills=['same queue','original order','barriers intact','recording segments; closed list atomic','single fence Signal','one flight per submission','title work never rejected']
x=50
for p in pills:
    w=tw(p,10.5)+24
    s+=rect(x,562,w,26,'#10243a',13,stroke='#2c4a6a',sw=1)
    s+=txt(x+w/2,579,p,10.5,TEXT,'600','middle')
    x+=w+10
s+=txt(50,603,'Estimated payload = commands × 64 B + refs × 16 B (an estimate, not measured Metal wired memory).',9.8,MUTED)
s+='</svg>\n'
open(f'{OUT}/architecture.svg','w').write(s)

# ---------------- submission benchmark chart ----------------
rows=list(csv.DictReader(open('docs/data/submission_benchmark.csv')))
W,H=1200,610
s=begin(W,H,'Submission splitting benchmark')
s+=header('Adaptive submission benchmark — before / after sizing','Measured Wine run: 32 host lists, each one real 4-byte copy and 100 counted commands. Original static uses legacy limits on the current path; tiny-work timings vary.')
labels=['Original\nstatic','NORMAL','ELEVATED','HIGH','CRITICAL']
short=['Original static','NORMAL','ELEVATED','HIGH','CRITICAL']
cols=[SLATE,CYAN,GREEN,AMBER,RED]
# left panel payload
px,py,pw,ph=40,112,520,420
s+=box(px,py,pw,ph)
s+=txt(px+20,py+30,'Max estimated payload per part',15,TEXT,'700')
s+=txt(px+20,py+50,'KiB · estimate = commands × 64 B + refs × 16 B; label shows max commands',10.2,MUTED)
x0=px+160; xmax=px+pw-150; bw=xmax-x0; y0=py+78; rowh=58
for v in [0,25,50,75,100]:
    x=x0+bw*v/100
    s+=line(x,y0-6,x,y0+len(rows)*rowh-4,GRID,1)
    s+=txt(x,py+ph-18,str(v),9.5,MUTED,'400','middle')
for i,r in enumerate(rows):
    y=y0+i*rowh
    val=float(r['max_est_kib'])
    s+=txt(px+20,y+18,short[i],11.5,TEXT,'600')
    w=bw*val/100
    s+=rect(x0,y-4,max(w,2),26,cols[i],5,extra=f'opacity="0.9"')
    s+=txt(x0+w+8,y+13,f'{val:g} KiB · {int(r["max_commands"]):,} cmds',10.5,TEXT,'600')
s+=txt(px+20,py+ph-38,'Estimated payload: 100.0 KiB static → 6.2 KiB under CRITICAL',10.6,CYAN,'600')
# right panel commit
cx,cy,cw,ch=600,112,560,196
s+=box(cx,cy,cw,ch)
s+=txt(cx+20,cy+28,'Total ExecuteCommandLists commit time',14.5,TEXT,'700')
s+=txt(cx+20,cy+46,'µs for the 32-list request across all parts (measured)',10.2,MUTED)
x0=cx+150; xmax=cx+cw-85; bw=xmax-x0; y0=cy+66; rowh=24
for i,r in enumerate(rows):
    y=y0+i*rowh
    val=float(r['total_commit_us']); w=bw*val/32.6
    s+=txt(cx+20,y+12,short[i],10.2,MUTED,'500')
    s+=rect(x0,y, max(w,2),14,cols[i],3)
    s+=txt(x0+max(w,2)+6,y+11,f'{val:g} µs',9.8,TEXT,'600')
# right panel wall
wx,wy,ww,wh=600,326,560,206
s+=box(wx,wy,ww,wh)
s+=txt(wx+20,wy+28,'Total wall time',14.5,TEXT,'700')
s+=txt(wx+20,wy+46,'µs · includes commit, wait and overhead',10.2,MUTED)
x0=wx+150; xmax=wx+ww-85; bw=xmax-x0; y0=wy+64; rowh=25
for i,r in enumerate(rows):
    y=y0+i*rowh
    val=float(r['wall_us']); w=bw*val/3300
    s+=txt(wx+20,y+12,short[i],10.2,MUTED,'500')
    s+=rect(x0,y,max(w,2),15,cols[i],3)
    s+=txt(x0+max(w,2)+6,y+11,f'{val:g} µs',9.8,TEXT,'600')
s+=txt(40,580,'Measured planning cost: 263 ns per 32-run request · host list creation: about 29 µs each · CRITICAL adds 32 calls and ~3.1 ms wait in this run. No measured Metal wired memory exists.',10.2,MUTED)
s+='</svg>\n'
open(f'{OUT}/submission-benchmark.svg','w').write(s)

# ---------------- fps chart ----------------
fps=list(csv.DictReader(open('docs/data/fps_benchmarks.csv')))
W,H=1200,560
s=begin(W,H,'Frame rate benchmarks: route and stationary boat')
s+=header('Frame rate benchmarks — target 20 FPS','Measured average FPS on RTX 3050 Laptop 4 GB, 1280 × 720 output, 640 × 360 internal. Every run falls short of the 20 FPS target.')
def panel(x,y,w,h,title,sub,items,highlight,scale_max=22):
    out=box(x,y,w,h)
    out+=txt(x+20,y+30,title,15,TEXT,'700')
    out+=txt(x+20,y+49,sub,10.2,MUTED)
    x0=x+182; xmax=x+w-38; bw=xmax-x0; y0=y+76; rowh=min(37,(h-116)/max(len(items),1))
    for v in [0,10,20]:
        gx=x0+bw*v/scale_max
        out+=line(gx,y0-8,gx,y0+len(items)*rowh-4,GRID,1)
        out+=txt(gx,y+h-22,str(v),9.5,MUTED,'400','middle')
    tx=x0+bw*20/scale_max
    out+=line(tx,y0-12,tx,y0+len(items)*rowh+2,RED,1.5,'4 4')
    out+=txt(tx-5,y0-14,'20 FPS target',9,RED,'600','end')
    for i,(lab,val,note) in enumerate(items):
        yy=y0+i*rowh
        col=CYAN if highlight in lab else BLUE
        if 'baseline' in lab: col=SLATE
        out+=txt(x+20,yy+15,lab,10.4,TEXT if highlight in lab else MUTED,'600' if highlight in lab else '500')
        wbar=bw*val/scale_max
        out+=rect(x0,yy+1,max(wbar,2),17,col,4,extra=f'opacity="{0.95 if highlight in lab else 0.72}"')
        out+=txt(x0+wbar+6,yy+14,f'{val:.2f}',10.3,TEXT if highlight in lab else '#cbd5e1','700' if highlight in lab else '600')
    return out
def fpsval(dataset,build,scene):
    r=next(x for x in fps if x['dataset']==dataset and x['build']==build and x['scene']==scene)
    return float(r['fps'])
route_items=[
 ('Dathi v17 capture (diag)',fpsval('Dathi v17','Dathi Build v17','Route (capture)'),'capture/diagnostics'),
 ('aa03d6a + GPU fills',fpsval('December route','aa03d6a + GPU fills','Route'),'diagnostics build'),
 ('c4a0f0b + GPU fills',fpsval('December route','c4a0f0b + GPU fills','Route'),'diagnostics build'),
 ('aa03d6a + queue hints',fpsval('December route','aa03d6a + fills + queue hints','Route'),'diagnostics build'),
 ('Dathi v9',fpsval('Dathi v9','2a69da3','Route'),'first 30 reports'),
 ('Monitor v13',fpsval('Monitor v16','v13 profiling/AB','Route'),'profiling + A/B'),
 ('Dathi v17 release',fpsval('Dathi v17','Dathi Build v17','Route'),'release, no captures'),
 ('Monitor v14',fpsval('Monitor v16','v14 release','Route'),'release, no captures'),
 ('c4a0f0b baseline',fpsval('December route','c4a0f0b baseline','Route'),'diagnostics build'),
]
boat_items=[
 ('Dathi v17 release',fpsval('Dathi v17','Dathi Build v17','Stationary boat'),'next 49 intervals'),
 ('aa03d6a + hints (next 14)',fpsval('December boat','aa03d6a + fills + queue hints','Boat (next 14)'),'with queue hints'),
 ('Monitor v13',fpsval('Monitor v16','v13 profiling/AB','Stationary boat'),'stationary boat'),
 ('aa03d6a fills (next 14)',fpsval('December boat','aa03d6a + GPU fills','Boat (next 14)'),'without hints'),
 ('Monitor v14',fpsval('Monitor v16','v14 release','Stationary boat'),'stationary boat'),
 ('Dathi v9',fpsval('Dathi v9','2a69da3','Stationary boat'),'next 30 reports'),
]
s+=panel(40,112,550,390,'Route — average FPS','First 30 intervals after initial pipelines resolve',route_items,'Dathi v17 release')
s+=panel(610,112,550,390,'Stationary boat — average FPS','Measured after the route window; not travel',boat_items,'Dathi v17 release')
s+=txt(40,530,'Different runs change instrumentation, cache state and settings. Use matched windows; no measured route or boat run reached 20 FPS. Values: docs/data/fps_benchmarks.csv.',10,MUTED)
s+='</svg>\n'
open(f'{OUT}/fps-benchmarks.svg','w').write(s)

# ---------------- gta vi dashboard ----------------
win=list(csv.DictReader(open('docs/data/gta_vi_part7_windows.csv')))
mem=list(csv.DictReader(open('docs/data/gta_vi_part7_memory.csv')))
total_end=max(int(r['elapsed_s']) for r in win)
gaps=[int(win[i+1]['elapsed_s'])-int(win[i]['elapsed_s']) for i in range(len(win)-1)]
multi_gaps=sum(1 for g in gaps if g>1)
total_req=sum(int(r['requests']) for r in win)
total_parts=sum(int(r['parts']) for r in win)
total_split=sum(int(r['split_requests']) for r in win)
f_sig=sum(int(r['fences_signalled']) for r in win)
f_comp=sum(int(r['fences_completed']) for r in win)
f_fail=sum(int(r['fence_failures']) for r in win)
req_by={s:sum(int(r['req_'+s.lower()]) for r in win) for s in ['NORMAL','ELEVATED','HIGH','CRITICAL']}
last=mem[-1]
host_end=float(last['accounted_host_mb']); gpu_end=float(last['gpu_mb']); card_end=float(last['card_in_use_mb'])
W,H=1200,900
s=begin(W,H,'GTA VI direct launch under Wine: final 240 second run')
s+=header('GTA VI direct launch under Wine — final 240 s run','Part 7 v0.6.0 on Apple M3 8 GB. Startup screen, 30.0 fps, 13 draws/frame, 0 dropped. No Prestream, scene change or playable world.')
# KPI cards
kpis=[(f'{total_req:,}','requests',CYAN),(f'{total_parts:,}','parts',GREEN),(f'{total_split:,}','split requests',BLUE),(f'{f_comp:,} / {f_sig:,}','completed / signalled fences',PURPLE),(f'{f_fail}','fence failures',AMBER),(f'{host_end:,.0f} / {gpu_end:,.0f} MB','host / GPU accounted',ORANGE)]
for i,(v,l,c) in enumerate(kpis):
    x=40+i*188; y=112; w=178; h=68
    s+=box(x,y,w,h)
    s+=rect(x,y+13,3,h-26,c,2)
    s+=txt(x+14,y+33,v,17,TEXT,'800')
    s+=txt(x+14,y+53,l,9.8,MUTED)
# Panel A requests by pressure, positioned at real elapsed time
ax,ay,aw,ah=40,202,1120,190
s+=box(ax,ay,aw,ah)
s+=txt(ax+18,ay+27,'Submission requests per diagnostic window by memory pressure',14,TEXT,'700')
s+=txt(ax+18,ay+44,f"{len(win)} logged windows over {total_end} s (rate-limited; {multi_gaps} multi-second gaps) · NORMAL {req_by['NORMAL']:,} · ELEVATED {req_by['ELEVATED']:,} · HIGH {req_by['HIGH']:,} · CRITICAL {req_by['CRITICAL']:,} requests",9.8,MUTED)
px0=ax+58; px1=ax+aw-24; py0=ay+66; py1=ay+ah-26
maxreq=max(sum(int(r[k]) for k in ['req_normal','req_elevated','req_high','req_critical']) for r in win)
ymaxreq=((maxreq+49)//50)*50
stepreq=50
for v in range(0,ymaxreq+1,stepreq):
    yy=py1-(py1-py0)*v/ymaxreq
    s+=line(px0,yy,px1,yy,GRID,1); s+=txt(px0-8,yy+3,str(v),9,MUTED,'400','end')
s+=line(px0,py1,px1,py1,BORDER,1)
bw=(px1-px0)/total_end
for r in win:
    x=px0+bw*int(r['elapsed_s']); y=py1
    for key,col in [('req_normal',CYAN),('req_elevated',AMBER),('req_high',ORANGE),('req_critical',RED)]:
        v=int(r[key])
        if v:
            hh=(py1-py0)*v/ymaxreq
            s+=rect(x,y-hh,max(bw*0.86,0.9),hh,col,0,extra='opacity="0.9"')
            y-=hh
for j,(lab,t) in enumerate([('23:26:10',0),('23:27:30',80),('23:28:50',160),('23:29:58',total_end)]):
    x=px0+(px1-px0)*t/total_end
    s+=txt(min(x,px1-2),py1+14,lab,8.8,MUTED,'400','end' if j==3 else 'start')
# legend
lx=px1-360; ly=ay+21
for lab,col in [('NORMAL',CYAN),('ELEVATED',AMBER),('HIGH',ORANGE),('CRITICAL',RED)]:
    s+=rect(lx,ly-9,9,9,col,2); s+=txt(lx+13,ly,lab,9,MUTED); lx+=76
# Panel B memory
bx,by,bw_,bh=40,408,1120,210
s+=box(bx,by,bw_,bh)
s+=txt(bx+18,by+27,'Memory over the run — accounting and system counts, not wired memory',14,TEXT,'700')
s+=txt(bx+18,by+44,f'{len(mem)} logged memory snapshots · host accounted, GPU texture pool, system card in use and RAM short (MB)',9.8,MUTED)
legs=[('Card in use',BLUE),('Accounted host',CYAN),('GPU pool',GREEN),('RAM short',RED)]
lx=bx+bw_-360; ly=by+27
for lab,col in legs:
    s+=line(lx,ly-4,lx+16,ly-4,col,2.5); s+=txt(lx+21,ly,lab,9,MUTED); lx+=90
gx0=bx+65; gx1=bx+bw_-28; gy0=by+66; gy1=by+bh-30
ymax=2000
for v in [0,500,1000,1500,2000]:
    yy=gy1-(gy1-gy0)*v/ymax
    s+=line(gx0,yy,gx1,yy,GRID,1); s+=txt(gx0-8,yy+3,f'{v:,}',9,MUTED,'400','end')
for i,(lab,t) in enumerate([('23:26:10',0),('23:27:30',80),('23:28:50',160),('23:29:58',total_end)]):
    x=gx0+(gx1-gx0)*t/total_end
    s+=txt(x,gy1+15,lab,8.8,MUTED,'400','middle' if i in (1,2) else ('start' if i==0 else 'end'))
def series(key,col,width=2.2):
    pts=[]
    for r in mem:
        xx=gx0+(gx1-gx0)*int(r['elapsed_s'])/total_end
        yy=gy1-(gy1-gy0)*float(r[key])/ymax
        pts.append((xx,yy))
    out=poly(pts,col,width)
    for xx,yy in pts: out+=f'<circle cx="{xx:.1f}" cy="{yy:.1f}" r="2.1" fill="{col}"/>'
    return out
s+=series('card_in_use_mb',BLUE)
s+=series('accounted_host_mb',CYAN)
s+=series('gpu_mb',GREEN)
s+=series('ram_short_mb',RED)
def endy(key): return gy1-(gy1-gy0)*float(mem[-1][key])/ymax
s+=txt(gx1-4,endy('card_in_use_mb')-7,f'{card_end:,.0f}',9.5,BLUE,'700','end')
s+=txt(gx1-4,endy('accounted_host_mb')-7,f'{host_end:,.0f}',9.5,CYAN,'700','end')
s+=txt(gx1-4,endy('gpu_mb')+13,f'{gpu_end:,.0f}',9.5,GREEN,'700','end')
# Panel C max part estimate vs active cap
cx,cy,cw,ch=40,634,1120,190
s+=box(cx,cy,cw,ch)
maxpart=max(float(r['max_part_est_kib']) for r in win)
s+=txt(cx+18,cy+27,'Max part estimated payload per diagnostic window vs active cap',14,TEXT,'700')
s+=txt(cx+18,cy+44,f'KiB estimate · max {maxpart:g} KiB atomic run vs 32 KiB CRITICAL cap · dashed = active cap (128 ELEVATED / 64 HIGH or step-down / 32 CRITICAL)',9.8,MUTED)
gx0=cx+60; gx1=cx+cw-28; gy0=cy+66; gy1=cy+ch-28
ymaxp=140
for v in [0,32,64,96,128]:
    yy=gy1-(gy1-gy0)*v/ymaxp
    s+=line(gx0,yy,gx1,yy,GRID,1); s+=txt(gx0-8,yy+3,str(v),9,MUTED,'400','end')
for i,(lab,t) in enumerate([('23:26:10',0),('23:27:30',80),('23:28:50',160),('23:29:58',total_end)]):
    x=gx0+(gx1-gx0)*t/total_end
    s+=txt(x,gy1+15,lab,8.8,MUTED,'400','middle' if i in (1,2) else ('start' if i==0 else 'end'))
bw=(gx1-gx0)/total_end
for r in win:
    v=float(r['max_part_est_kib']); hh=(gy1-gy0)*v/ymaxp
    col=RED if float(r['limit_payload_kib'])<=32 else AMBER
    s+=rect(gx0+bw*int(r['elapsed_s']),gy1-hh,max(bw*0.86,0.9),hh,col,0,extra='opacity="0.82"')
pts=[]; prev_y=None
for r in win:
    x=gx0+bw*int(r['elapsed_s']); v=float(r['limit_payload_kib'])
    yy=gy1-(gy1-gy0)*v/ymaxp
    if prev_y is not None: pts.append((x,prev_y))
    pts.append((x,yy)); prev_y=yy
s+=poly(pts,'#e2e8f0',1.6,'none','stroke-dasharray="5 4" opacity="0.85"')
s+=txt(40,860,f'Endpoint accounting: host {host_end:,.0f} MB (shadow {last["shadow_mb"]} + textures {last["host_textures_mb"]}), GPU {gpu_end:,.0f} MB, system card in use {card_end:,.0f} MB, reclaimed {float(last["reclaimed_mb"]):,.0f} MB in {last["reclaim_passes"]} passes, {f_fail} failed fences. CSV: docs/data/gta_vi_part7_windows.csv and gta_vi_part7_memory.csv.',9.8,MUTED)
s+='</svg>\n'
open(f'{OUT}/gta-vi-dashboard.svg','w').write(s)

# ---------------- codebase dashboard ----------------
code=list(csv.DictReader(open('docs/data/code_stats.csv')))
tests=list(csv.DictReader(open('docs/data/test_results.csv')))
total_lines=sum(int(r['rust_lines']) for r in code)
total_files=sum(int(r['rust_files']) for r in code)
total_tests=sum(int(r['test_attributes']) for r in code)
tp=sum(int(r['passed']) for r in tests); ti=sum(int(r['ignored']) for r in tests); tf=sum(int(r['failed']) for r in tests)
csv_count=len(glob.glob('docs/data/*.csv')); json_count=len(glob.glob('docs/data/*.json')); ds_count=csv_count+json_count
W,H=1200,660
s=begin(W,H,'Repository at a glance: code and test statistics')
s+=header('Repository at a glance — code and verification data',f"v{PS['version']} tree · {PS['workspace_packages']} packages · {PS['rust_files']} Rust files · {PS['rust_lines']:,} lines · {PS['test_attributes']:,} tests")
# left code bars
x,y,w,h=40,112,600,470
s+=box(x,y,w,h)
s+=txt(x+20,y+30,'Rust lines by package',15,TEXT,'700')
s+=txt(x+20,y+49,'Line counts include tests; sorted largest first',10.2,MUTED)
code_sorted=sorted(code,key=lambda r:int(r['rust_lines']),reverse=True)
labelmap={'crates/victory-gpu':'victory-gpu','crates/victory-shader':'victory-shader','crates/victory-hle':'victory-hle','crates/victory-loader':'victory-loader','crates/victory-formats':'victory-formats','apps/victory':'apps/victory','crates/victory-pe':'victory-pe','crates/victory-core':'victory-core','xtask':'xtask','crates/victory-pipeline':'victory-pipeline','crates/victory-game':'victory-game'}
maxv=max(int(r['rust_lines']) for r in code); x0=x+150; xmax=x+w-104; bw=xmax-x0; y0=y+76; rowh=32
scale_max=((maxv+19999)//20000)*20000
for gv in [0,scale_max//2,scale_max]:
    gx=x0+bw*gv/scale_max; s+=line(gx,y0-6,gx,y0+len(code_sorted)*rowh-4,GRID,1); s+=txt(gx,y+h-16,f'{gv/1000:g}k',9,MUTED,'400','middle')
for i,r in enumerate(code_sorted):
    yy=y0+i*rowh; v=int(r['rust_lines']); wb=bw*v/scale_max
    col=CYAN if r['area']=='crates/victory-gpu' else BLUE if r['area'].startswith('crates/') else PURPLE
    s+=txt(x+20,yy+14,labelmap.get(r['area'],r['area']),10.1,TEXT if r['area']=='crates/victory-gpu' else MUTED,'600' if r['area']=='crates/victory-gpu' else '500')
    s+=rect(x0,yy,max(wb,2),15,col,3,extra='opacity="0.86"')
    s+=txt(x0+wb+6,yy+12,f'{v:,}',9.6,TEXT,'600')
s+=txt(x+20,y+h-34,f'Total: {total_lines:,} lines · {total_tests:,} test attributes · {total_files} Rust files across {len(code)} packages',9.8,CYAN,'600')
# right tests bars
tx,ty,tw,th=670,112,490,470
s+=box(tx,ty,tw,th)
s+=txt(tx+20,ty+30,'Part 8 verified test suites (Wine)',15,TEXT,'700')
s+=txt(tx+20,ty+49,'Passed tests reported in the Part 8 verification run',10.2,MUTED)
names={'sync::tests':'sync','submit::tests':'submit::tests','shadow::':'shadow','host::tests (descriptor skipped)':'host::tests','indirect::tests::host_*':'indirect host','mem::tests':'mem','host::submit_tests':'host::submit','queue::tests':'queue','host::late_tests':'late','host::relay_tests':'relay','fence::tests':'fence','list::tests':'list','indirect stats':'indirect stats'}
ts=sorted(tests,key=lambda r:int(r['passed']),reverse=True)
x0=tx+142; xmax=tx+tw-46; bw=xmax-x0; y0=ty+76; rowh=27
maxp=((max(int(r['passed']) for r in tests)+19)//20)*20
for gv in [0,maxp//2,maxp]:
    gx=x0+bw*gv/maxp; s+=line(gx,y0-6,gx,y0+len(ts)*rowh-4,GRID,1); s+=txt(gx,ty+th-16,str(gv),9,MUTED,'400','middle')
for i,r in enumerate(ts):
    yy=y0+i*rowh; v=int(r['passed']); wb=bw*v/maxp
    col=GREEN if i==0 or r['suite'] in ('sync::tests','submit::tests') else BLUE
    s+=txt(tx+20,yy+13,names.get(r['suite'],r['suite']),9.6,TEXT if r['suite'] in ('shadow::','sync::tests','submit::tests') else MUTED,'600' if r['suite'] in ('shadow::','sync::tests','submit::tests') else '500')
    s+=rect(x0,yy,max(wb,2),13,col,3,extra='opacity="0.86"')
    s+=txt(x0+wb+6,yy+11,str(v),9.4,TEXT,'600')
s+=txt(tx+20,ty+th-34,f'{tp} passed · {ti} ignored (measurement tests + 1 pre-existing) · {tf} failed in these suites',9.8,GREEN,'600')
s+=txt(40,622,f'Relevant suites: {tp} passed, {ti} ignored, {tf} failed. Full parallel lib run also hit pre-existing Wine/D3DMetal failures and hangs (README). Datasets: {ds_count} files ({csv_count} CSV + {json_count} JSON) · {PS["docs_pages"]} docs pages.',9.2,MUTED)
s+='</svg>\n'
open(f'{OUT}/codebase-dashboard.svg','w').write(s)

# ---------------- roadmap ----------------
W,H=1200,420
s=begin(W,H,'Milestones from Part 3 to Part 8')
s+=header('Milestones on codex/fps20-4gb','Versions 0.2.1 to 0.6.1. Part 8 is the latest completed part; Parts 9–10 are not included.')
mil=[
 ('v0.2.1','Part 3','Ambient shader recovery',['Wine compile fixes','shader model 5.1 checks','ambient stand-in passes'],'#38bdf8'),
 ('v0.3.0','Part 4','Shadow memory architecture',['large buffers use 4 MiB cells','no whole copies ≥16 MiB','new diagnostics'],'#818cf8'),
 ('v0.4.0','Part 5','Windowed shadow memory',['demand-driven cell windows','reuse and invalidation','240 s title run to scene change'],'#a78bfa'),
 ('v0.5.0','Part 6','Adaptive memory management',['4 pressure states','admission and eviction','pressure drives policy'],'#34d399'),
 ('v0.6.0','Part 7','Adaptive Metal submission',['pressure-aware parts','one fence, order preserved','0 fence failures final run'],'#22d3ee'),
 ('v0.6.1','Part 8','GPU sync & crash recovery',['submission state model','fences · deps · timeouts','L1–L4 recovery path'],'#f472b6'),
]
x0=32; cy=235; cardw=176; gap=12
s+=line(x0+10,cy-115,1170,cy-115,'#29415e',2)
for i,(ver,part,title,items,col) in enumerate(mil):
    x=x0+i*(cardw+gap)
    s+=f'<circle cx="{x+cardw/2:.1f}" cy="{cy-115}" r="9" fill="{BG}" stroke="{col}" stroke-width="3"/>'
    s+=f'<circle cx="{x+cardw/2:.1f}" cy="{cy-115}" r="3" fill="{col}"/>'
    s+=box(x,cy-78,cardw,214)
    s+=rect(x,cy-78,cardw,5,col,2)
    s+=txt(x+15,cy-52,f'{ver}  ·  {part}',11,col,'700')
    s+=txt(x+15,cy-27,title,13,TEXT,'700')
    for j,it in enumerate(items):
        s+=txt(x+15,cy+1+j*23,'· '+it,10.2,MUTED)
    if part=='Part 8':
        s+=rect(x+10,cy+94,cardw-20,26,'#0f2f3c',7,stroke=CYAN,sw=1)
        s+=txt(x+cardw/2,cy+111,'CURRENT  ·  v0.6.1',9.2,CYAN,'700','middle')
s+=txt(40,400,'Latest completed part: Part 8 (v0.6.1). Parts 9–10 are not included. Statistics and sources: docs/STATISTICS.md.',9.5,MUTED)
s+='</svg>\n'
open(f'{OUT}/roadmap.svg','w').write(s)

files=sorted(glob.glob(f'{OUT}/*.svg'))
for f in files:
    print(f, os.path.getsize(f))
print(f'wrote {len(files)} SVG files from docs/data')
