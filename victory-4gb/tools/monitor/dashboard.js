// SPDX-License-Identifier: GPL-3.0-or-later
// Offline dashboard. Logs are data, never markup or commands.
'use strict';
const $ = id => document.getElementById(id);
const num = Number.isFinite;
const f = (v, d=1) => num(v) ? v.toLocaleString('es-CO',{minimumFractionDigits:d,maximumFractionDigits:d}) : '—';
const time = t => num(t) ? new Date(t).toLocaleTimeString('es-CO',{hour12:false}) : '—';
const fields = [
  ['rate','FPS del intervalo',2,1],['ms','Última media · ms/cuadro',1,-1],
  ['at50','Cuadros en ≤50 ms · %',1,1],['frameP90','P90 por cuadro · ms',2,-1],
  ['frameMax','Cuadro más lento · ms',2,-1],['within50','Cuadros en ≤50 ms',0],['frameSamples','Cuadros cronometrados',0],
  ['prep','Preparación · ms',1,-1],['copy','Copias · ms',1,-1],['tex','Texturas · ms',1,-1],
  ['back','Retorno a CPU · ms',1,-1],['gpuWait','Espera de GPU · ms',1,-1],['wait','Espera de pipelines · ms',1,-1],
  ['busy','Cola GPU ocupada · %',1],['idle','Cola GPU vacía · ms',1,-1],
  ['prepIdle','Cola vacía durante el envío · ms',1,-1],['titleIdle','Cola vacía a la espera del juego · ms',1,-1],
  ['first','Primera llamada de lista · ms',1,-1],['firstSubmit','Primer envío tras presentar · ms',1,-1],
  ['refresh','Actualizaciones · ms',1,-1],['heapWait','Espera de descriptores · ms',1,-1],
  ['guard','Guardas de memoria · ms',1,-1],['scanMB','Comparación en CPU · MB',1],
  ['fills','Rellenos GPU / cuadro',1],['own','VRAM del motor · MiB',0],
  ['texMiB','Texturas del juego · MiB',1],['texLimit','Límite fijo de texturas · MiB',0],
  ['texPct','Uso del límite de texturas · %',1],
  ['texFull','Pasadas iniciadas sin espacio · intervalo',0],
  ['texReleased','Copias liberadas · intervalo',0],['texRemade','Copias recreadas · intervalo',0],
  ['texSlots','Descriptores en cola',0],['texDue','Listos para revisar',0],
  ['texDuePct','Listos en la cola · %',1],['texAge','Mayor antigüedad · cuadros',0],
  ['texAway','En espera de memoria',0],
  ['aliasDirectPct','Copias directas entre formatos · %',1],
  ['aliasCopies','Copias entre formatos / cuadro',2],['aliasDirect','Copias directas / cuadro',2],
  ['aliasStaged','Paso intermedio · MiB / cuadro',2,-1],['aliasReused','Copias reutilizadas / cuadro',2],
  ['aliasReadSkips','Reusos tras leer el origen / cuadro',2],
  ['aliasRefresh','Copias extra por invalidación / cuadro',2],
  ['cardWork','GPU en envíos · ms',1],['cardGap','GPU entre envíos · ms',1],
  ['hashPasses','Cálculos de hash / cuadro',0],['hashPieces','Bloques tras subir / cuadro',0],
  ['comparePasses','Pasadas de comparación / cuadro',0],['checked','Bloques comparados / cuadro',0],
  ['fetched','Bloques recuperados / cuadro',0],['fetchedPct','Recuperados / comparados · %',2],
  ['uploadMB','Copias a GPU · MB',1],['readbackMB','Copias de GPU · MB',1],
  ['fetchWait','Espera de lectura de GPU · ms',1,-1],
  ['budget','Presupuesto local · MiB',0],['shared','Memoria compartida · MiB',0],
  ['draw','Dibujos / cuadro',0],['dropped','Sin pipeline / cuadro',0],
  ['dropProfile','Omisiones por perfil / cuadro',1],['profilePct','Por perfil entre las omisiones · %',2],
  ['dropCompiling','Omitidas al compilar / cuadro',2,-1],['dropOther','Otras omisiones / cuadro',2,-1],
  ['directCS','Cómputo directo / cuadro',1],['indirectCS','Cómputo indirecto / cuadro',1],
  ['indirectGraphics','Gráficos indirectos / cuadro',1],['indirectRecorded','Indirectos grabados / cuadro',1],
  ['indirectSkipped','Indirectos omitidos / cuadro',1],['indirectPct','Indirectos grabados · %',2],
  ['meshCalls','Llamadas de malla agrupables / cuadro',2],['meshAppended','Registros de malla anexados / cuadro',2],
  ['meshReduced','Llamadas ahorradas en lotes de malla · %',2],['hashJoined','Envíos de hash evitados / cuadro',1],
  ['indirect','Omitidos / cuadro · pulso',0],['pending','Pipelines en preparación',0,-1],
  ['requestedGroups','Grupos de malla pedidos / cuadro',0],['emptied','Registros sin presupuesto / cuadro',2,-1],
  ['clamps','Validaciones de indirectos / cuadro',0],['groupWaits','Esperas por barreras / cuadro',0],
  ['reusedWait','Esperas reutilizadas / cuadro',2],['reusedClamp','Reutilizadas al validar / cuadro',2],
  ['timedIndirect','Perfil GPU · indirectos · ms',1],['timedCompute','Perfil GPU · cómputo directo · ms',1],
  ['timedClamp','Perfil GPU · validación · ms',1],['timedMesh','Perfil GPU · malla directa · ms',1],
  ['timedAlias','Perfil GPU · copias de alias · ms',1],['timedTotal','Perfil GPU · total · ms',1],
  ['timedCalls','Comandos cronometrados / cuadro',1],['overwritten','Tiempos sobrescritos / cuadro',1,-1],
  ['overCapacity','Sin espacio de consulta / cuadro',1,-1],['unavailable','Tiempos no disponibles / cuadro',1,-1],
  ['shaderFails','Shaders fallidos observados',0,-1],['n','Cuadros del intervalo',0],['dt','Intervalo · s',2],['ab','Fase A/B · bits',0]
];
// Numerical reports only. v8 without and with queue hints, then v9 A/B.
const demo = [
  [
    {"t":1797263714918,"rate":6.718637,"n":38,"dt":5.655909,"fps":8.1,"ms":123.9,"prep":59.8,"copy":15.2,"tex":4,"back":11,"wait":25.8,"refresh":12.1,"draw":5100,"pending":0,"dropped":132,"indirect":516,"own":2965,"budget":3322,"shared":4926,"scanMB":30.7},
    {"t":1797263720348,"rate":7.735527,"n":42,"dt":5.429494,"fps":7.5,"ms":133.4,"prep":47.3,"copy":17.6,"tex":4,"back":14.5,"wait":8.3,"refresh":15.7,"draw":3780,"pending":0,"dropped":123,"indirect":516,"own":2970,"budget":3333,"shared":4835,"scanMB":29.4},
    {"t":1797263725591,"rate":9.727263,"n":51,"dt":5.242996,"fps":10.9,"ms":91.9,"prep":46.9,"copy":14.4,"tex":6,"back":11.8,"wait":2,"refresh":11.3,"draw":2262,"pending":0,"dropped":188,"indirect":516,"own":2973,"budget":3331,"shared":4839,"scanMB":28.2},
    {"t":1797263730816,"rate":5.741708,"n":30,"dt":5.224926,"fps":6.9,"ms":144.9,"prep":43.3,"copy":13.3,"tex":5.2,"back":13.2,"wait":17.7,"refresh":11.1,"draw":4087,"pending":0,"dropped":147,"indirect":542,"own":2975,"budget":3333,"shared":4912,"scanMB":32.8},
    {"t":1797263736075,"rate":9.126209,"n":48,"dt":5.259577,"fps":7.7,"ms":130.2,"prep":43.4,"copy":15,"tex":4.2,"back":10.6,"wait":3.3,"refresh":12.3,"draw":2913,"pending":0,"dropped":150,"indirect":516,"own":2981,"budget":3333,"shared":4835,"scanMB":31.5},
    {"t":1797263741272,"rate":11.160966,"n":58,"dt":5.196683,"fps":10.8,"ms":92.8,"prep":44.3,"copy":13.6,"tex":5.2,"back":12.6,"wait":0.2,"refresh":10.6,"draw":2870,"pending":0,"dropped":127,"indirect":513,"own":2982,"budget":3331,"shared":4896,"scanMB":27.5},
    {"t":1797263746486,"rate":12.466238,"n":65,"dt":5.214083,"fps":15,"ms":66.5,"prep":50.2,"copy":15,"tex":4.1,"back":13.8,"wait":0.7,"refresh":12.2,"draw":2621,"pending":0,"dropped":133,"indirect":514,"own":2984,"budget":3338,"shared":4818,"scanMB":30.1},
    {"t":1797263751600,"rate":15.64258,"n":80,"dt":5.114246,"fps":16.9,"ms":59.1,"prep":41,"copy":11.9,"tex":3.7,"back":14.3,"wait":0,"refresh":9.4,"draw":1952,"pending":0,"dropped":121,"indirect":506,"own":2985,"budget":3333,"shared":4762,"scanMB":30.9},
    {"t":1797263756735,"rate":16.360199,"n":84,"dt":5.134412,"fps":16.9,"ms":59.3,"prep":41.6,"copy":12.1,"tex":3.8,"back":14.3,"wait":0,"refresh":9.7,"draw":1955,"pending":0,"dropped":125,"indirect":504,"own":2986,"budget":3325,"shared":4771,"scanMB":30.2},
    {"t":1797263761985,"rate":11.6182,"n":61,"dt":5.250383,"fps":4.8,"ms":208.7,"prep":61.4,"copy":20.2,"tex":5.4,"back":14.9,"wait":18.2,"refresh":15.9,"draw":4373,"pending":0,"dropped":183,"indirect":545,"own":2992,"budget":3331,"shared":4789,"scanMB":29.2},
    {"t":1797263767119,"rate":14.609315,"n":75,"dt":5.133711,"fps":15.3,"ms":65.2,"prep":45.7,"copy":13.8,"tex":3.9,"back":14.2,"wait":0,"refresh":10.9,"draw":2781,"pending":0,"dropped":121,"indirect":530,"own":2993,"budget":3331,"shared":4781,"scanMB":30.2},
    {"t":1797263772333,"rate":13.809029,"n":72,"dt":5.21398,"fps":14.3,"ms":70,"prep":47.4,"copy":15.2,"tex":3.1,"back":13.5,"wait":0,"refresh":11.9,"draw":3104,"pending":0,"dropped":122,"indirect":504,"own":2994,"budget":3327,"shared":4829,"scanMB":29.1},
    {"t":1797263777535,"rate":13.648521,"n":71,"dt":5.202029,"fps":10.5,"ms":94.9,"prep":64.3,"copy":21.9,"tex":4,"back":16.3,"wait":2.1,"refresh":17.4,"draw":4926,"pending":0,"dropped":135,"indirect":489,"own":3007,"budget":3331,"shared":4867,"scanMB":31.7},
    {"t":1797263782749,"rate":11.506705,"n":60,"dt":5.214351,"fps":11.8,"ms":84.9,"prep":55.2,"copy":17.7,"tex":5.1,"back":15.3,"wait":0.7,"refresh":12.8,"draw":5128,"pending":0,"dropped":126,"indirect":496,"own":3008,"budget":3331,"shared":4847,"scanMB":29.9},
    {"t":1797263787874,"rate":11.708162,"n":60,"dt":5.12463,"fps":11.8,"ms":84.8,"prep":48.6,"copy":15.7,"tex":3.5,"back":14.5,"wait":0,"refresh":12.1,"draw":4751,"pending":0,"dropped":130,"indirect":502,"own":3008,"budget":3339,"shared":4843,"scanMB":29.5},
    {"t":1797263793024,"rate":13.979331,"n":72,"dt":5.150461,"fps":12.3,"ms":81.5,"prep":58.1,"copy":21.4,"tex":3.4,"back":15.4,"wait":0.1,"refresh":16.6,"draw":5112,"pending":0,"dropped":287,"indirect":471,"own":3009,"budget":3327,"shared":4879,"scanMB":29.8},
    {"t":1797263798140,"rate":14.073366,"n":72,"dt":5.116047,"fps":14.9,"ms":67.1,"prep":52.2,"copy":15.6,"tex":4.4,"back":14.4,"wait":0,"refresh":12.9,"draw":3208,"pending":0,"dropped":114,"indirect":466,"own":3014,"budget":3339,"shared":4837,"scanMB":29.7},
    {"t":1797263803348,"rate":12.288772,"n":64,"dt":5.208006,"fps":11.7,"ms":85.2,"prep":47.2,"copy":14.4,"tex":3.4,"back":14,"wait":0.3,"refresh":11.1,"draw":4795,"pending":0,"dropped":112,"indirect":466,"own":3017,"budget":3331,"shared":4855,"scanMB":30.1},
    {"t":1797263808546,"rate":12.697975,"n":66,"dt":5.197679,"fps":12.8,"ms":78.3,"prep":57,"copy":19.2,"tex":5,"back":15.2,"wait":0,"refresh":15.4,"draw":3937,"pending":0,"dropped":324,"indirect":512,"own":3017,"budget":3339,"shared":4823,"scanMB":29},
    {"t":1797263813699,"rate":13.196061,"n":68,"dt":5.153053,"fps":11.4,"ms":88.1,"prep":59,"copy":21.3,"tex":4.1,"back":14.5,"wait":0.2,"refresh":15.9,"draw":5387,"pending":0,"dropped":130,"indirect":486,"own":3084,"budget":3367,"shared":4872,"scanMB":30},
    {"t":1797263818959,"rate":12.167578,"n":64,"dt":5.25988,"fps":13.4,"ms":74.4,"prep":48.2,"copy":15.5,"tex":4.4,"back":11,"wait":0.1,"refresh":12.4,"draw":2697,"pending":0,"dropped":96,"indirect":498,"own":3077,"budget":3367,"shared":4802,"scanMB":31.5},
    {"t":1797263824298,"rate":12.361231,"n":66,"dt":5.339274,"fps":11.9,"ms":84,"prep":41,"copy":12.7,"tex":3.4,"back":9.6,"wait":0.4,"refresh":11.9,"draw":1813,"pending":0,"dropped":176,"indirect":402,"own":3088,"budget":3367,"shared":4769,"scanMB":26},
    {"t":1797263829480,"rate":11.579902,"n":60,"dt":5.181391,"fps":12.9,"ms":77.8,"prep":44,"copy":12.1,"tex":4.5,"back":12.5,"wait":0,"refresh":9.9,"draw":2061,"pending":0,"dropped":147,"indirect":478,"own":3094,"budget":3367,"shared":4665,"scanMB":31.3},
    {"t":1797263835114,"rate":9.406668,"n":53,"dt":5.634301,"fps":6.4,"ms":157,"prep":54.1,"copy":13.6,"tex":1.1,"back":16.5,"wait":16.2,"refresh":12.8,"draw":1964,"pending":0,"dropped":135,"indirect":316,"own":3115,"budget":3367,"shared":4687,"scanMB":23.3},
    {"t":1797263840417,"rate":8.484964,"n":45,"dt":5.303499,"fps":8.4,"ms":119.7,"prep":51,"copy":18.8,"tex":6.7,"back":14.2,"wait":0,"refresh":15.9,"draw":3845,"pending":0,"dropped":398,"indirect":388,"own":3114,"budget":3367,"shared":4818,"scanMB":29.3},
    {"t":1797263845559,"rate":12.641023,"n":65,"dt":5.141989,"fps":20.1,"ms":49.8,"prep":36.4,"copy":10.5,"tex":3,"back":7.5,"wait":1.5,"refresh":8.5,"draw":1034,"pending":0,"dropped":111,"indirect":385,"own":3109,"budget":3367,"shared":4864,"scanMB":24.5},
    {"t":1797263851012,"rate":15.405548,"n":84,"dt":5.452581,"fps":16.2,"ms":61.6,"prep":47.6,"copy":14.7,"tex":3.6,"back":13.8,"wait":5.9,"refresh":12,"draw":3330,"pending":0,"dropped":110,"indirect":490,"own":3110,"budget":3367,"shared":4800,"scanMB":34.1},
    {"t":1797263856245,"rate":14.524017,"n":76,"dt":5.232712,"fps":16.2,"ms":61.5,"prep":48,"copy":14.4,"tex":3.7,"back":11.1,"wait":0.5,"refresh":11.7,"draw":3553,"pending":0,"dropped":95,"indirect":497,"own":3125,"budget":3367,"shared":4769,"scanMB":29.4},
    {"t":1797263861431,"rate":14.655354,"n":76,"dt":5.185818,"fps":14.7,"ms":68.3,"prep":49.7,"copy":14.8,"tex":4.1,"back":11.4,"wait":0,"refresh":12.1,"draw":3543,"pending":0,"dropped":96,"indirect":497,"own":3125,"budget":3367,"shared":4683,"scanMB":28.9},
    {"t":1797263866638,"rate":15.362673,"n":80,"dt":5.207427,"fps":15.3,"ms":65.3,"prep":48.1,"copy":14.2,"tex":3.8,"back":11.5,"wait":0.1,"refresh":11.5,"draw":3567,"pending":0,"dropped":100,"indirect":499,"own":3125,"budget":3367,"shared":4665,"scanMB":29.5},
    {"t":1797263871754,"rate":14.464417,"n":74,"dt":5.116003,"fps":13.9,"ms":71.7,"prep":54,"copy":16.9,"tex":4.2,"back":11.9,"wait":0,"refresh":13.9,"draw":3559,"pending":0,"dropped":95,"indirect":508,"own":3125,"budget":3358,"shared":4656,"scanMB":29.6},
    {"t":1797263876949,"rate":14.630747,"n":76,"dt":5.19454,"fps":15.1,"ms":66.4,"prep":48.2,"copy":14.4,"tex":3.9,"back":11.5,"wait":0,"refresh":11.5,"draw":3549,"pending":0,"dropped":99,"indirect":499,"own":3126,"budget":3367,"shared":4657,"scanMB":29.3},
    {"t":1797263882036,"rate":14.939506,"n":76,"dt":5.087183,"fps":15.8,"ms":63.4,"prep":48.3,"copy":14.6,"tex":3.8,"back":11.4,"wait":0,"refresh":11.6,"draw":3548,"pending":0,"dropped":90,"indirect":485,"own":3126,"budget":3367,"shared":4657,"scanMB":29.1},
    {"t":1797263887172,"rate":15.576649,"n":80,"dt":5.135893,"fps":15.8,"ms":63.2,"prep":47.9,"copy":14,"tex":3.8,"back":11.2,"wait":0,"refresh":11.2,"draw":3501,"pending":0,"dropped":93,"indirect":486,"own":3126,"budget":3367,"shared":4658,"scanMB":29.4},
    {"t":1797263892314,"rate":14.97362,"n":77,"dt":5.142377,"fps":15.6,"ms":64.1,"prep":48.8,"copy":14.9,"tex":3.9,"back":11.5,"wait":0,"refresh":12.3,"draw":3520,"pending":0,"dropped":105,"indirect":495,"own":3126,"budget":3367,"shared":4661,"scanMB":29.4},
    {"t":1797263897480,"rate":15.484952,"n":80,"dt":5.166306,"fps":15.9,"ms":62.9,"prep":48.1,"copy":14,"tex":3.8,"back":11.5,"wait":0,"refresh":11.3,"draw":3499,"pending":0,"dropped":94,"indirect":482,"own":3123,"budget":3367,"shared":4673,"scanMB":29.2},
    {"t":1797263902734,"rate":15.228361,"n":80,"dt":5.253356,"fps":15.5,"ms":64.4,"prep":47.5,"copy":14,"tex":3.7,"back":11.8,"wait":0,"refresh":11.2,"draw":3532,"pending":0,"dropped":94,"indirect":506,"own":3123,"budget":3367,"shared":4656,"scanMB":29.2},
    {"t":1797263907881,"rate":15.930828,"n":82,"dt":5.147253,"fps":15.8,"ms":63.1,"prep":48.7,"copy":14.1,"tex":3.9,"back":11.2,"wait":0,"refresh":11.5,"draw":3478,"pending":0,"dropped":89,"indirect":480,"own":3123,"budget":3367,"shared":4657,"scanMB":29.2},
    {"t":1797263913032,"rate":16.501423,"n":85,"dt":5.151071,"fps":16.5,"ms":60.6,"prep":45.5,"copy":14.1,"tex":3.6,"back":11.4,"wait":0,"refresh":11,"draw":3449,"pending":0,"dropped":90,"indirect":477,"own":3123,"budget":3367,"shared":4663,"scanMB":29.4},
    {"t":1797263918213,"rate":15.439404,"n":80,"dt":5.181547,"fps":14.7,"ms":67.9,"prep":52.6,"copy":15.8,"tex":3.3,"back":12.6,"wait":0.1,"refresh":12.9,"draw":3363,"pending":0,"dropped":95,"indirect":483,"own":3123,"budget":3367,"shared":4658,"scanMB":29.1},
    {"t":1797263923296,"rate":15.542312,"n":79,"dt":5.082899,"fps":15.7,"ms":63.5,"prep":49.8,"copy":15.5,"tex":3.8,"back":11.2,"wait":0,"refresh":12.9,"draw":3459,"pending":0,"dropped":91,"indirect":485,"own":3123,"budget":3367,"shared":4657,"scanMB":29.1},
    {"t":1797263928443,"rate":16.1286,"n":83,"dt":5.146138,"fps":16.4,"ms":61,"prep":47.7,"copy":14,"tex":3.7,"back":11.4,"wait":0,"refresh":11.1,"draw":3465,"pending":0,"dropped":90,"indirect":476,"own":3123,"budget":3367,"shared":4685,"scanMB":29.2},
    {"t":1797263933582,"rate":15.56578,"n":80,"dt":5.139479,"fps":15.8,"ms":63.1,"prep":48.7,"copy":14.9,"tex":3.8,"back":11.3,"wait":0,"refresh":11.5,"draw":3602,"pending":0,"dropped":90,"indirect":492,"own":3123,"budget":3367,"shared":4685,"scanMB":29.4},
    {"t":1797263938749,"rate":16.064941,"n":83,"dt":5.16653,"fps":16.2,"ms":61.8,"prep":47.3,"copy":14.3,"tex":3.6,"back":11.3,"wait":0,"refresh":11.2,"draw":3529,"pending":0,"dropped":104,"indirect":499,"own":3123,"budget":3367,"shared":4677,"scanMB":29.4}
  ],
  [
    {"t":1797263267160,"rate":7.649624,"n":45,"dt":5.882642,"fps":7.4,"ms":134.8,"prep":61.3,"copy":23.3,"tex":4.4,"back":12.5,"wait":15.2,"refresh":15.3,"draw":4595,"pending":0,"dropped":114,"indirect":516,"own":3042,"budget":3367,"shared":4949,"scanMB":26.2},
    {"t":1797263272660,"rate":9.453873,"n":52,"dt":5.500391,"fps":9.5,"ms":105.6,"prep":47,"copy":13.6,"tex":3.6,"back":11.4,"wait":3.1,"refresh":11.9,"draw":3562,"pending":0,"dropped":159,"indirect":530,"own":3045,"budget":3367,"shared":5020,"scanMB":28.1},
    {"t":1797263278068,"rate":9.616035,"n":52,"dt":5.407634,"fps":7.8,"ms":128.4,"prep":46.7,"copy":14.6,"tex":4.1,"back":11.3,"wait":2.1,"refresh":12.1,"draw":3932,"pending":0,"dropped":125,"indirect":520,"own":3048,"budget":3367,"shared":5023,"scanMB":31.7},
    {"t":1797263283412,"rate":8.045293,"n":43,"dt":5.34474,"fps":9.1,"ms":110.5,"prep":62.8,"copy":24.5,"tex":4.5,"back":14.2,"wait":16.1,"refresh":20.2,"draw":2645,"pending":0,"dropped":127,"indirect":530,"own":3070,"budget":3367,"shared":4936,"scanMB":29.5},
    {"t":1797263288887,"rate":7.853834,"n":43,"dt":5.475033,"fps":11.8,"ms":84.6,"prep":48.8,"copy":16.3,"tex":3.6,"back":14.6,"wait":0,"refresh":13.3,"draw":4428,"pending":0,"dropped":135,"indirect":526,"own":3071,"budget":3367,"shared":4976,"scanMB":31.9},
    {"t":1797263294222,"rate":11.99794,"n":64,"dt":5.334249,"fps":13.2,"ms":75.8,"prep":44.1,"copy":14.3,"tex":3.3,"back":12.4,"wait":0,"refresh":11.8,"draw":2464,"pending":0,"dropped":131,"indirect":525,"own":3076,"budget":3367,"shared":4959,"scanMB":29.4},
    {"t":1797263299523,"rate":14.14607,"n":75,"dt":5.301826,"fps":12.6,"ms":79.4,"prep":47.2,"copy":15.3,"tex":4.6,"back":11.5,"wait":0.4,"refresh":12.3,"draw":2681,"pending":0,"dropped":150,"indirect":510,"own":3077,"budget":3367,"shared":4858,"scanMB":30.9},
    {"t":1797263304767,"rate":14.87442,"n":78,"dt":5.243902,"fps":15,"ms":66.5,"prep":43.2,"copy":12.3,"tex":4.4,"back":14.2,"wait":0,"refresh":9.9,"draw":1865,"pending":0,"dropped":119,"indirect":487,"own":3078,"budget":3367,"shared":4790,"scanMB":30.2},
    {"t":1797263309972,"rate":13.64137,"n":71,"dt":5.204756,"fps":14.2,"ms":70.5,"prep":46.6,"copy":14.8,"tex":3,"back":14.2,"wait":0.2,"refresh":12,"draw":3395,"pending":0,"dropped":126,"indirect":474,"own":3080,"budget":3367,"shared":4807,"scanMB":30.1},
    {"t":1797263315234,"rate":11.972796,"n":63,"dt":5.261929,"fps":13.6,"ms":73.8,"prep":45.4,"copy":14.2,"tex":3.2,"back":13.3,"wait":10.1,"refresh":11,"draw":3050,"pending":0,"dropped":128,"indirect":470,"own":3081,"budget":3367,"shared":4819,"scanMB":29.9},
    {"t":1797263320458,"rate":14.356089,"n":75,"dt":5.224264,"fps":11.9,"ms":84.2,"prep":53.8,"copy":16.8,"tex":5.1,"back":14.7,"wait":0,"refresh":13.2,"draw":3196,"pending":0,"dropped":135,"indirect":500,"own":3082,"budget":3367,"shared":4847,"scanMB":30.2},
    {"t":1797263325669,"rate":12.089889,"n":63,"dt":5.210966,"fps":5.8,"ms":171.6,"prep":54.9,"copy":17.3,"tex":5.9,"back":11.5,"wait":0.4,"refresh":14.6,"draw":2684,"pending":0,"dropped":138,"indirect":506,"own":3083,"budget":3367,"shared":4967,"scanMB":28.7},
    {"t":1797263330872,"rate":11.915815,"n":62,"dt":5.203169,"fps":11.2,"ms":89.1,"prep":49.1,"copy":16.2,"tex":3.3,"back":13.9,"wait":0,"refresh":12.1,"draw":4946,"pending":0,"dropped":137,"indirect":548,"own":3084,"budget":3367,"shared":4972,"scanMB":30.7},
    {"t":1797263336106,"rate":10.699996,"n":56,"dt":5.233647,"fps":8.8,"ms":113,"prep":64.3,"copy":20.2,"tex":4.5,"back":17.3,"wait":0.6,"refresh":15.1,"draw":4863,"pending":0,"dropped":126,"indirect":506,"own":3085,"budget":3367,"shared":4871,"scanMB":29.2},
    {"t":1797263341392,"rate":9.836936,"n":52,"dt":5.286199,"fps":10.9,"ms":92,"prep":53.4,"copy":18.2,"tex":6.3,"back":13.8,"wait":0,"refresh":14.9,"draw":2526,"pending":0,"dropped":207,"indirect":485,"own":3086,"budget":3367,"shared":4914,"scanMB":29.6},
    {"t":1797263346540,"rate":12.433348,"n":64,"dt":5.147447,"fps":12.8,"ms":78.3,"prep":54.3,"copy":18.5,"tex":4.4,"back":15.9,"wait":0.2,"refresh":14.1,"draw":4194,"pending":0,"dropped":126,"indirect":488,"own":3086,"budget":3367,"shared":4932,"scanMB":31.4},
    {"t":1797263351635,"rate":14.914975,"n":76,"dt":5.09555,"fps":11.9,"ms":83.8,"prep":51.7,"copy":18,"tex":3.6,"back":12.9,"wait":0.3,"refresh":13.5,"draw":4591,"pending":0,"dropped":123,"indirect":485,"own":3091,"budget":3367,"shared":4947,"scanMB":29.7},
    {"t":1797263356728,"rate":11.978089,"n":61,"dt":5.092632,"fps":12.8,"ms":77.8,"prep":53,"copy":17.1,"tex":4.8,"back":15,"wait":0,"refresh":13,"draw":4082,"pending":0,"dropped":127,"indirect":475,"own":3092,"budget":3359,"shared":4954,"scanMB":30.2},
    {"t":1797263361942,"rate":12.657517,"n":66,"dt":5.214293,"fps":12.8,"ms":78.1,"prep":57,"copy":19,"tex":3.8,"back":18.3,"wait":1.1,"refresh":14.9,"draw":3500,"pending":0,"dropped":139,"indirect":467,"own":3092,"budget":3367,"shared":4891,"scanMB":30.2},
    {"t":1797263367170,"rate":12.05055,"n":63,"dt":5.227977,"fps":11.6,"ms":86.1,"prep":48.2,"copy":16.9,"tex":3.2,"back":14.8,"wait":0,"refresh":12.9,"draw":5136,"pending":0,"dropped":125,"indirect":464,"own":3094,"budget":3367,"shared":5002,"scanMB":29.6},
    {"t":1797263372314,"rate":13.218645,"n":68,"dt":5.144249,"fps":13.5,"ms":74.3,"prep":44.5,"copy":14,"tex":4.2,"back":10.4,"wait":0,"refresh":10.8,"draw":2598,"pending":0,"dropped":102,"indirect":494,"own":3086,"budget":3367,"shared":4852,"scanMB":30.5},
    {"t":1797263377517,"rate":14.992319,"n":78,"dt":5.202664,"fps":15.6,"ms":64.2,"prep":40.9,"copy":11.8,"tex":3.1,"back":12.6,"wait":1.9,"refresh":9.3,"draw":1798,"pending":0,"dropped":124,"indirect":377,"own":3108,"budget":3367,"shared":4772,"scanMB":30.2},
    {"t":1797263382748,"rate":12.999655,"n":68,"dt":5.230908,"fps":8.9,"ms":112.3,"prep":35.4,"copy":9.9,"tex":2.9,"back":10.3,"wait":3.7,"refresh":8.4,"draw":1229,"pending":0,"dropped":123,"indirect":352,"own":3124,"budget":3367,"shared":4775,"scanMB":27.2},
    {"t":1797263388180,"rate":9.019916,"n":49,"dt":5.432423,"fps":9.5,"ms":105.4,"prep":39,"copy":12.5,"tex":3.2,"back":12.9,"wait":17.6,"refresh":10.7,"draw":1947,"pending":0,"dropped":167,"indirect":299,"own":3129,"budget":3367,"shared":4777,"scanMB":25.8},
    {"t":1797263393839,"rate":4.771618,"n":27,"dt":5.658458,"fps":5.5,"ms":181.3,"prep":48.5,"copy":16.8,"tex":8.4,"back":9.9,"wait":1.6,"refresh":13.4,"draw":3278,"pending":0,"dropped":276,"indirect":489,"own":3128,"budget":3367,"shared":4960,"scanMB":29.3},
    {"t":1797263399659,"rate":6.872856,"n":40,"dt":5.819997,"fps":9.5,"ms":104.9,"prep":47.9,"copy":13.9,"tex":8.9,"back":10.5,"wait":17.2,"refresh":10.6,"draw":2929,"pending":0,"dropped":156,"indirect":500,"own":3123,"budget":3367,"shared":4903,"scanMB":28.9},
    {"t":1797263404836,"rate":11.974769,"n":62,"dt":5.177553,"fps":8.8,"ms":113.5,"prep":40.3,"copy":11.9,"tex":3.8,"back":9.8,"wait":2.6,"refresh":9.6,"draw":3540,"pending":0,"dropped":106,"indirect":499,"own":3138,"budget":3359,"shared":4886,"scanMB":31.3},
    {"t":1797263409999,"rate":14.721227,"n":76,"dt":5.162613,"fps":15,"ms":66.6,"prep":52,"copy":16.2,"tex":4.3,"back":11.8,"wait":0.1,"refresh":12.6,"draw":3528,"pending":0,"dropped":100,"indirect":494,"own":3138,"budget":3367,"shared":4813,"scanMB":29.4},
    {"t":1797263415164,"rate":16.069588,"n":83,"dt":5.165036,"fps":15.9,"ms":62.9,"prep":45.4,"copy":13.4,"tex":3.8,"back":11,"wait":0,"refresh":10.6,"draw":3484,"pending":0,"dropped":88,"indirect":484,"own":3139,"budget":3351,"shared":4820,"scanMB":29.4},
    {"t":1797263420319,"rate":15.712077,"n":81,"dt":5.15527,"fps":15.9,"ms":63,"prep":49.4,"copy":15.3,"tex":4.1,"back":11.6,"wait":0.6,"refresh":11.8,"draw":3480,"pending":0,"dropped":88,"indirect":485,"own":3139,"budget":3350,"shared":4816,"scanMB":29.6},
    {"t":1797263425475,"rate":14.934614,"n":77,"dt":5.155808,"fps":15.5,"ms":64.6,"prep":46.5,"copy":14,"tex":3.9,"back":11.1,"wait":0,"refresh":11.1,"draw":3478,"pending":0,"dropped":88,"indirect":485,"own":3140,"budget":3367,"shared":4835,"scanMB":29.4},
    {"t":1797263430618,"rate":15.750092,"n":81,"dt":5.142827,"fps":14.9,"ms":67,"prep":52,"copy":16.2,"tex":4.2,"back":11.9,"wait":0,"refresh":12.5,"draw":3467,"pending":0,"dropped":88,"indirect":485,"own":3140,"budget":3351,"shared":4810,"scanMB":29.5},
    {"t":1797263435799,"rate":15.635384,"n":81,"dt":5.180557,"fps":16.2,"ms":61.6,"prep":46.9,"copy":14.4,"tex":3.7,"back":11.3,"wait":1.6,"refresh":11.4,"draw":3426,"pending":0,"dropped":92,"indirect":487,"own":3140,"budget":3367,"shared":4806,"scanMB":29.4},
    {"t":1797263440984,"rate":15.619284,"n":81,"dt":5.185897,"fps":15.5,"ms":64.4,"prep":49.1,"copy":14.7,"tex":4.1,"back":11.6,"wait":0,"refresh":11.7,"draw":3444,"pending":0,"dropped":91,"indirect":487,"own":3140,"budget":3367,"shared":4815,"scanMB":29.4},
    {"t":1797263446286,"rate":15.844058,"n":84,"dt":5.301672,"fps":16.2,"ms":61.6,"prep":46.8,"copy":13.6,"tex":4.4,"back":11.1,"wait":0,"refresh":10.9,"draw":3435,"pending":0,"dropped":88,"indirect":495,"own":3140,"budget":3367,"shared":4807,"scanMB":29.4},
    {"t":1797263451522,"rate":16.041519,"n":84,"dt":5.236412,"fps":16.4,"ms":60.8,"prep":45.7,"copy":13.7,"tex":3.7,"back":11.2,"wait":0,"refresh":10.7,"draw":3444,"pending":0,"dropped":90,"indirect":485,"own":3136,"budget":3367,"shared":4793,"scanMB":29.4},
    {"t":1797263456687,"rate":15.877251,"n":82,"dt":5.164622,"fps":16.2,"ms":61.6,"prep":47.3,"copy":13.8,"tex":3.8,"back":10.9,"wait":0,"refresh":10.9,"draw":3476,"pending":0,"dropped":88,"indirect":485,"own":3136,"budget":3367,"shared":4791,"scanMB":29},
    {"t":1797263461921,"rate":15.285875,"n":80,"dt":5.23359,"fps":16.1,"ms":62.3,"prep":45.1,"copy":13.7,"tex":3.6,"back":11.1,"wait":0,"refresh":10.5,"draw":3481,"pending":0,"dropped":93,"indirect":511,"own":3137,"budget":3367,"shared":4802,"scanMB":29.3},
    {"t":1797263467119,"rate":16.350833,"n":85,"dt":5.198512,"fps":16.5,"ms":60.5,"prep":45.4,"copy":14.1,"tex":3.6,"back":11.1,"wait":0,"refresh":11.2,"draw":3459,"pending":0,"dropped":88,"indirect":481,"own":3137,"budget":3367,"shared":4807,"scanMB":29.4},
    {"t":1797263472297,"rate":15.450207,"n":80,"dt":5.177924,"fps":15.1,"ms":66.3,"prep":50.2,"copy":14.1,"tex":4.1,"back":11.6,"wait":0,"refresh":11.6,"draw":3449,"pending":0,"dropped":88,"indirect":485,"own":3137,"budget":3367,"shared":4799,"scanMB":29.2},
    {"t":1797263477504,"rate":16.133422,"n":84,"dt":5.206583,"fps":16.4,"ms":61,"prep":44.7,"copy":13.2,"tex":3.6,"back":11.1,"wait":0,"refresh":10.4,"draw":3458,"pending":0,"dropped":88,"indirect":479,"own":3137,"budget":3367,"shared":4802,"scanMB":29.5},
    {"t":1797263482687,"rate":16.205495,"n":84,"dt":5.183427,"fps":16.4,"ms":61.2,"prep":43.3,"copy":13,"tex":3.5,"back":10.9,"wait":0,"refresh":10.1,"draw":3449,"pending":0,"dropped":88,"indirect":477,"own":3137,"budget":3367,"shared":4811,"scanMB":29.3},
    {"t":1797263487869,"rate":16.210805,"n":84,"dt":5.181729,"fps":16.1,"ms":62.1,"prep":43.7,"copy":12.5,"tex":3.5,"back":10.9,"wait":0.1,"refresh":10,"draw":3459,"pending":0,"dropped":88,"indirect":485,"own":3137,"budget":3367,"shared":4807,"scanMB":29.5},
    {"t":1797263493052,"rate":16.400702,"n":85,"dt":5.182705,"fps":16.7,"ms":60,"prep":46.1,"copy":13.5,"tex":3.6,"back":11.3,"wait":0,"refresh":10.8,"draw":3453,"pending":0,"dropped":88,"indirect":481,"own":3137,"budget":3367,"shared":4808,"scanMB":29.5}
  ],
  [
    {"t":1797268909404,"fps":9.4,"ms":106,"prep":42.3,"copy":13.2,"tex":4,"gpu":0.6,"back":13.1,"draw":3727,"dropped":126,"pending":0,"indirect":516,"n":45,"dt":5.48486,"rate":8.204403,"wait":5.9,"own":3036,"budget":3347,"shared":4896,"busy":70,"idle":31.5,"gpuWait":0.6,"heapWait":3.6,"refresh":11.1,"scanMB":31.3,"guard":9.8,"fills":1.2,"shaderFails":1,"ab":1},
    {"t":1797268914669,"fps":8.6,"ms":116.2,"prep":45.7,"copy":16.1,"tex":4.2,"gpu":0,"back":10.8,"draw":2166,"dropped":171,"pending":0,"indirect":516,"n":54,"dt":5.265693,"rate":10.25506,"wait":2,"own":3046,"budget":3367,"shared":4934,"busy":47,"idle":61.2,"gpuWait":0,"heapWait":3.6,"refresh":13.4,"scanMB":28.9,"guard":7.6,"fills":2.67,"shaderFails":1,"ab":2},
    {"t":1797268920216,"fps":5,"ms":199.3,"prep":72.4,"copy":27.3,"tex":5.8,"gpu":0,"back":13.7,"draw":4083,"dropped":140,"pending":0,"indirect":514,"n":39,"dt":5.546487,"rate":7.031478,"wait":15.5,"own":3060,"budget":3367,"shared":4933,"busy":38,"idle":123.1,"gpuWait":0,"heapWait":5.4,"refresh":23.3,"scanMB":30.1,"guard":9.7,"fills":1,"shaderFails":1,"ab":3},
    {"t":1797268925609,"fps":7.8,"ms":127.8,"prep":47.4,"copy":14.7,"tex":4.5,"gpu":1.3,"back":12,"draw":2881,"dropped":166,"pending":0,"indirect":516,"n":48,"dt":5.393497,"rate":8.899606,"wait":6.8,"own":3062,"budget":3367,"shared":4903,"busy":50,"idle":64.5,"gpuWait":1.3,"heapWait":4.6,"refresh":12.2,"scanMB":33.2,"guard":11.4,"fills":14.12,"shaderFails":1,"ab":3},
    {"t":1797268930665,"fps":12.8,"ms":78,"prep":52.9,"copy":17.9,"tex":3.5,"gpu":1.4,"back":15.3,"draw":4057,"dropped":132,"pending":0,"indirect":526,"n":59,"dt":5.055304,"rate":11.67091,"wait":0.3,"own":3064,"budget":3367,"shared":4931,"busy":95,"idle":3.7,"gpuWait":1.4,"heapWait":5.3,"refresh":15.1,"scanMB":30.2,"guard":8.3,"fills":23,"shaderFails":1,"ab":0},
    {"t":1797268935881,"fps":13.7,"ms":73.1,"prep":45.3,"copy":12.3,"tex":4.4,"gpu":0.9,"back":13.6,"draw":2696,"dropped":158,"pending":0,"indirect":529,"n":68,"dt":5.216379,"rate":13.035863,"wait":1.2,"own":3066,"budget":3367,"shared":4882,"busy":82,"idle":13.2,"gpuWait":0.9,"heapWait":4.9,"refresh":10.3,"scanMB":31.3,"guard":7.4,"fills":26.07,"shaderFails":1,"ab":1},
    {"t":1797268941141,"fps":13.5,"ms":74.1,"prep":46.2,"copy":12.9,"tex":4.2,"gpu":1.1,"back":13.1,"draw":2244,"dropped":138,"pending":0,"indirect":514,"n":74,"dt":5.259694,"rate":14.06926,"wait":0,"own":3069,"budget":3367,"shared":4743,"busy":81,"idle":13.7,"gpuWait":1.1,"heapWait":5.2,"refresh":10.3,"scanMB":31.5,"guard":6.1,"fills":12.93,"shaderFails":1,"ab":2},
    {"t":1797268946294,"fps":15,"ms":66.8,"prep":44.5,"copy":12.3,"tex":4.2,"gpu":2.3,"back":13.6,"draw":1962,"dropped":129,"pending":0,"indirect":513,"n":74,"dt":5.153467,"rate":14.359265,"wait":0,"own":3070,"budget":3367,"shared":4799,"busy":87,"idle":8.4,"gpuWait":2.3,"heapWait":4.3,"refresh":10,"scanMB":29.8,"guard":6.2,"fills":6,"shaderFails":1,"ab":3},
    {"t":1797268951683,"fps":7.3,"ms":137.6,"prep":57.9,"copy":21.1,"tex":4.9,"gpu":0,"back":16,"draw":3396,"dropped":112,"pending":0,"indirect":443,"n":50,"dt":5.389051,"rate":9.278071,"wait":24.1,"own":3070,"budget":3367,"shared":4812,"busy":50,"idle":68.6,"gpuWait":0,"heapWait":4.4,"refresh":16.3,"scanMB":29.5,"guard":6,"fills":0.75,"shaderFails":1,"ab":0},
    {"t":1797268956975,"fps":13.3,"ms":75.2,"prep":48.2,"copy":13.6,"tex":4.7,"gpu":0.4,"back":13.5,"draw":2767,"dropped":122,"pending":0,"indirect":507,"n":69,"dt":5.291933,"rate":13.038714,"wait":0,"own":3071,"budget":3367,"shared":4788,"busy":79,"idle":15.7,"gpuWait":0.4,"heapWait":4.8,"refresh":11.3,"scanMB":30.2,"guard":6.4,"fills":7.86,"shaderFails":1,"ab":1},
    {"t":1797268962122,"fps":12.4,"ms":80.5,"prep":51.5,"copy":15.7,"tex":5.3,"gpu":0.6,"back":14.5,"draw":3662,"dropped":142,"pending":0,"indirect":506,"n":67,"dt":5.146312,"rate":13.019032,"wait":0,"own":3072,"budget":3367,"shared":4790,"busy":86,"idle":11.7,"gpuWait":0.6,"heapWait":5,"refresh":12.5,"scanMB":30.5,"guard":6.5,"fills":17.69,"shaderFails":1,"ab":2},
    {"t":1797268967337,"fps":11.3,"ms":88.8,"prep":60.7,"copy":17.5,"tex":5.3,"gpu":0,"back":14.3,"draw":2905,"dropped":146,"pending":0,"indirect":520,"n":43,"dt":5.215405,"rate":8.244806,"wait":0,"own":3079,"budget":3367,"shared":4867,"busy":72,"idle":24.5,"gpuWait":0,"heapWait":5.5,"refresh":14.5,"scanMB":30.3,"guard":10.9,"fills":15.08,"shaderFails":1,"ab":2},
    {"t":1797268972553,"fps":11.6,"ms":86,"prep":54.4,"copy":17.7,"tex":5.4,"gpu":21.7,"back":14.5,"draw":4783,"dropped":129,"pending":0,"indirect":506,"n":54,"dt":5.216209,"rate":10.352346,"wait":0.8,"own":3079,"budget":3367,"shared":4884,"busy":98,"idle":1.9,"gpuWait":21.7,"heapWait":4.6,"refresh":12.8,"scanMB":29.8,"guard":8.3,"fills":23,"shaderFails":1,"ab":3},
    {"t":1797268977714,"fps":11.6,"ms":86.3,"prep":53.5,"copy":16.8,"tex":3.5,"gpu":19.6,"back":13.2,"draw":4932,"dropped":143,"pending":0,"indirect":506,"n":59,"dt":5.160605,"rate":11.432768,"wait":0,"own":3080,"budget":3367,"shared":4893,"busy":97,"idle":2.9,"gpuWait":19.6,"heapWait":6.2,"refresh":13.3,"scanMB":28.7,"guard":8,"fills":42.58,"shaderFails":1,"ab":0},
    {"t":1797268982972,"fps":13.6,"ms":73.3,"prep":48.2,"copy":14.3,"tex":5.3,"gpu":1,"back":12.4,"draw":2597,"dropped":111,"pending":0,"indirect":495,"n":61,"dt":5.25811,"rate":11.601127,"wait":0,"own":3080,"budget":3367,"shared":4867,"busy":79,"idle":15.5,"gpuWait":1,"heapWait":4.8,"refresh":11.7,"scanMB":30.1,"guard":8.5,"fills":6.5,"shaderFails":1,"ab":1},
    {"t":1797268988264,"fps":16.6,"ms":60.1,"prep":46,"copy":13.1,"tex":3.5,"gpu":1.7,"back":14.4,"draw":2005,"dropped":123,"pending":0,"indirect":476,"n":67,"dt":5.291879,"rate":12.660909,"wait":0,"own":3085,"budget":3367,"shared":4860,"busy":90,"idle":6.2,"gpuWait":1.7,"heapWait":5.2,"refresh":10.8,"scanMB":30,"guard":8.7,"fills":5.76,"shaderFails":1,"ab":2},
    {"t":1797268993484,"fps":11.6,"ms":86.2,"prep":63.4,"copy":20.1,"tex":4.2,"gpu":6.9,"back":15.5,"draw":4755,"dropped":118,"pending":0,"indirect":435,"n":66,"dt":5.220216,"rate":12.643155,"wait":0,"own":3088,"budget":3367,"shared":4906,"busy":99,"idle":0.6,"gpuWait":6.9,"heapWait":5.1,"refresh":16.5,"scanMB":28.5,"guard":8.5,"fills":44.75,"shaderFails":1,"ab":3},
    {"t":1797268998715,"fps":12.7,"ms":78.7,"prep":53.6,"copy":17.2,"tex":3.3,"gpu":12.4,"back":13.6,"draw":3158,"dropped":128,"pending":0,"indirect":452,"n":63,"dt":5.231366,"rate":12.042744,"wait":0,"own":3089,"budget":3367,"shared":4879,"busy":94,"idle":4.5,"gpuWait":12.4,"heapWait":5.5,"refresh":13.7,"scanMB":30.3,"guard":10,"fills":39.54,"shaderFails":1,"ab":0},
    {"t":1797269003895,"fps":12,"ms":83.7,"prep":64.4,"copy":19.8,"tex":5.4,"gpu":0,"back":17,"draw":3376,"dropped":125,"pending":0,"indirect":503,"n":61,"dt":5.179629,"rate":11.776905,"wait":1.4,"own":3092,"budget":3367,"shared":4904,"busy":79,"idle":17.7,"gpuWait":0,"heapWait":6.2,"refresh":16,"scanMB":30,"guard":12.1,"fills":8.75,"shaderFails":1,"ab":0},
    {"t":1797269009102,"fps":13.5,"ms":74.2,"prep":45.4,"copy":13.7,"tex":3,"gpu":18.8,"back":10.4,"draw":2651,"dropped":102,"pending":0,"indirect":515,"n":61,"dt":5.207364,"rate":11.71418,"wait":0.2,"own":3093,"budget":3367,"shared":4889,"busy":98,"idle":1.3,"gpuWait":18.8,"heapWait":3.9,"refresh":11.2,"scanMB":31.2,"guard":9.7,"fills":29.14,"shaderFails":1,"ab":1},
    {"t":1797269014304,"fps":12.3,"ms":81.4,"prep":52.1,"copy":14.3,"tex":4.1,"gpu":8.1,"back":13.2,"draw":1829,"dropped":213,"pending":0,"indirect":433,"n":69,"dt":5.202074,"rate":13.26394,"wait":2.7,"own":3090,"budget":3367,"shared":4744,"busy":82,"idle":14.3,"gpuWait":8.1,"heapWait":7.4,"refresh":11.9,"scanMB":28.9,"guard":9.6,"fills":3.85,"shaderFails":1,"ab":2},
    {"t":1797269019427,"fps":12.9,"ms":77.7,"prep":44.6,"copy":12.6,"tex":2.7,"gpu":23.2,"back":14.1,"draw":1862,"dropped":161,"pending":0,"indirect":412,"n":74,"dt":5.122833,"rate":14.445132,"wait":0,"own":3100,"budget":3367,"shared":4699,"busy":92,"idle":5.8,"gpuWait":23.2,"heapWait":4.8,"refresh":10.5,"scanMB":30,"guard":6.3,"fills":3.15,"shaderFails":1,"ab":3},
    {"t":1797269025209,"fps":6.4,"ms":156,"prep":42.2,"copy":11.7,"tex":1.8,"gpu":13,"back":15.2,"draw":2152,"dropped":122,"pending":2,"indirect":345,"n":59,"dt":5.781824,"rate":10.204392,"wait":16.7,"own":3121,"budget":3367,"shared":4727,"busy":42,"idle":90.2,"gpuWait":13,"heapWait":3.5,"refresh":10,"scanMB":26.8,"guard":5.8,"fills":3.33,"shaderFails":1,"ab":0},
    {"t":1797269030342,"fps":8.9,"ms":112.5,"prep":42.2,"copy":12,"tex":2.5,"gpu":2.4,"back":13.5,"draw":2885,"dropped":153,"pending":0,"indirect":303,"n":42,"dt":5.133136,"rate":8.182133,"wait":2.8,"own":3127,"budget":3367,"shared":4862,"busy":58,"idle":47.2,"gpuWait":2.4,"heapWait":3.8,"refresh":10.9,"scanMB":26.1,"guard":15.1,"fills":2.89,"shaderFails":1,"ab":1},
    {"t":1797269035619,"fps":8.1,"ms":123.6,"prep":43.7,"copy":12.4,"tex":8.7,"gpu":0.7,"back":9.4,"draw":2556,"dropped":170,"pending":0,"indirect":467,"n":32,"dt":5.276527,"rate":6.064595,"wait":7.1,"own":3127,"budget":3367,"shared":4943,"busy":49,"idle":62.5,"gpuWait":0.7,"heapWait":3.4,"refresh":9.5,"scanMB":28.8,"guard":17.5,"fills":14.11,"shaderFails":1,"ab":2},
    {"t":1797269040985,"fps":13.5,"ms":73.9,"prep":46.7,"copy":13.4,"tex":4.9,"gpu":0,"back":11.6,"draw":3238,"dropped":119,"pending":0,"indirect":506,"n":61,"dt":5.366489,"rate":11.366836,"wait":9,"own":3122,"budget":3367,"shared":4834,"busy":72,"idle":20.4,"gpuWait":0,"heapWait":5,"refresh":10.5,"scanMB":31.3,"guard":6.7,"fills":10.93,"shaderFails":1,"ab":3},
    {"t":1797269046172,"fps":14.7,"ms":68.3,"prep":51.4,"copy":15.2,"tex":4.7,"gpu":0,"back":11.6,"draw":3592,"dropped":95,"pending":0,"indirect":506,"n":58,"dt":5.186699,"rate":11.18245,"wait":2.8,"own":3138,"budget":3351,"shared":4816,"busy":86,"idle":9.2,"gpuWait":0,"heapWait":5.7,"refresh":12,"scanMB":29.3,"guard":8.1,"fills":6.93,"shaderFails":1,"ab":0},
    {"t":1797269051334,"fps":15.5,"ms":64.7,"prep":49.3,"copy":14.8,"tex":4,"gpu":0.1,"back":11.4,"draw":3522,"dropped":88,"pending":0,"indirect":502,"n":78,"dt":5.162473,"rate":15.109038,"wait":0,"own":3138,"budget":3367,"shared":4755,"busy":91,"idle":5.7,"gpuWait":0.1,"heapWait":4.6,"refresh":11.6,"scanMB":29.4,"guard":5.9,"fills":19.44,"shaderFails":1,"ab":0},
    {"t":1797269056596,"fps":15,"ms":66.6,"prep":50.3,"copy":15.3,"tex":4.1,"gpu":0,"back":12.2,"draw":3578,"dropped":87,"pending":0,"indirect":506,"n":79,"dt":5.261874,"rate":15.013662,"wait":0.2,"own":3138,"budget":3367,"shared":4747,"busy":90,"idle":6.5,"gpuWait":0,"heapWait":5.3,"refresh":11.9,"scanMB":29.3,"guard":5.8,"fills":4.5,"shaderFails":1,"ab":1},
    {"t":1797269061797,"fps":15.3,"ms":65.2,"prep":49.5,"copy":14.8,"tex":4.1,"gpu":0,"back":11.3,"draw":3559,"dropped":87,"pending":0,"indirect":506,"n":79,"dt":5.200602,"rate":15.190549,"wait":0,"own":3138,"budget":3367,"shared":4741,"busy":94,"idle":3.8,"gpuWait":0,"heapWait":4.6,"refresh":11.6,"scanMB":29.4,"guard":5.6,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269067024,"fps":13.5,"ms":74.3,"prep":49.9,"copy":15.1,"tex":3.3,"gpu":0.6,"back":12.4,"draw":3478,"dropped":88,"pending":0,"indirect":469,"n":72,"dt":5.226804,"rate":13.775148,"wait":0,"own":3138,"budget":3367,"shared":4737,"busy":83,"idle":12.8,"gpuWait":0.6,"heapWait":4.2,"refresh":12,"scanMB":29.1,"guard":6.3,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269072183,"fps":14.6,"ms":68.5,"prep":51.6,"copy":15.6,"tex":4.2,"gpu":1.1,"back":11.9,"draw":3510,"dropped":87,"pending":0,"indirect":492,"n":75,"dt":5.159712,"rate":14.535695,"wait":0,"own":3139,"budget":3367,"shared":4729,"busy":90,"idle":6.7,"gpuWait":1.1,"heapWait":4.8,"refresh":12.2,"scanMB":29.5,"guard":5.5,"fills":0.13,"shaderFails":1,"ab":0},
    {"t":1797269077467,"fps":15.1,"ms":66.1,"prep":50.2,"copy":14.5,"tex":4.4,"gpu":0,"back":12.2,"draw":3479,"dropped":91,"pending":0,"indirect":491,"n":79,"dt":5.283719,"rate":14.95159,"wait":0.2,"own":3139,"budget":3367,"shared":4730,"busy":92,"idle":5.2,"gpuWait":0,"heapWait":5.5,"refresh":11.5,"scanMB":29.3,"guard":5.7,"fills":0.19,"shaderFails":1,"ab":1},
    {"t":1797269082619,"fps":14.4,"ms":69.3,"prep":50.8,"copy":15,"tex":4.4,"gpu":0.6,"back":11.4,"draw":3458,"dropped":90,"pending":0,"indirect":482,"n":76,"dt":5.151682,"rate":14.752463,"wait":0,"own":3139,"budget":3367,"shared":4736,"busy":89,"idle":7.4,"gpuWait":0.6,"heapWait":4.9,"refresh":11.9,"scanMB":29.1,"guard":5.7,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269087781,"fps":15.8,"ms":63.1,"prep":48.2,"copy":14.3,"tex":3.8,"gpu":0.3,"back":11.5,"draw":3475,"dropped":97,"pending":0,"indirect":499,"n":79,"dt":5.162008,"rate":15.304122,"wait":0,"own":3139,"budget":3367,"shared":4737,"busy":96,"idle":2.7,"gpuWait":0.3,"heapWait":4.5,"refresh":11.3,"scanMB":29.4,"guard":5.5,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269092873,"fps":15.7,"ms":63.8,"prep":47.9,"copy":14.1,"tex":3.9,"gpu":0.9,"back":11.5,"draw":3447,"dropped":87,"pending":0,"indirect":485,"n":76,"dt":5.091942,"rate":14.925543,"wait":0,"own":3135,"budget":3367,"shared":4729,"busy":95,"idle":3.4,"gpuWait":0.9,"heapWait":4,"refresh":11.2,"scanMB":29.3,"guard":5.3,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269097970,"fps":13.5,"ms":73.8,"prep":57.9,"copy":17.4,"tex":4.7,"gpu":0,"back":12.9,"draw":3426,"dropped":91,"pending":0,"indirect":499,"n":77,"dt":5.097297,"rate":15.106045,"wait":0,"own":3135,"budget":3367,"shared":4734,"busy":83,"idle":12.9,"gpuWait":0,"heapWait":5.7,"refresh":13.6,"scanMB":29.1,"guard":5.5,"fills":0,"shaderFails":1,"ab":0},
    {"t":1797269103107,"fps":16.2,"ms":61.7,"prep":49.2,"copy":14.8,"tex":3.8,"gpu":2.2,"back":11.6,"draw":3466,"dropped":96,"pending":0,"indirect":492,"n":79,"dt":5.136503,"rate":15.380114,"wait":0,"own":3135,"budget":3367,"shared":4737,"busy":99,"idle":0.6,"gpuWait":2.2,"heapWait":4.5,"refresh":11.6,"scanMB":29.3,"guard":5.6,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269108266,"fps":13.7,"ms":72.8,"prep":54,"copy":15.9,"tex":4.8,"gpu":0,"back":12.3,"draw":3493,"dropped":92,"pending":0,"indirect":499,"n":78,"dt":5.159342,"rate":15.118207,"wait":0,"own":3135,"budget":3367,"shared":4729,"busy":83,"idle":12.3,"gpuWait":0,"heapWait":5.9,"refresh":12.5,"scanMB":29.2,"guard":5.6,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269113512,"fps":15.5,"ms":64.7,"prep":49.9,"copy":14.4,"tex":4.1,"gpu":0,"back":11.9,"draw":3457,"dropped":88,"pending":0,"indirect":485,"n":81,"dt":5.246527,"rate":15.438785,"wait":0,"own":3135,"budget":3367,"shared":4721,"busy":93,"idle":4.6,"gpuWait":0,"heapWait":5.1,"refresh":11.5,"scanMB":29.1,"guard":5.4,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269118689,"fps":16.3,"ms":61.4,"prep":48.2,"copy":14.2,"tex":3.9,"gpu":2.1,"back":11.3,"draw":3447,"dropped":87,"pending":0,"indirect":485,"n":77,"dt":5.176586,"rate":14.874668,"wait":0,"own":3135,"budget":3367,"shared":4722,"busy":97,"idle":1.8,"gpuWait":2.1,"heapWait":4.6,"refresh":11,"scanMB":29.4,"guard":5.7,"fills":0,"shaderFails":1,"ab":0},
    {"t":1797269123892,"fps":14.7,"ms":68,"prep":53,"copy":15.9,"tex":4.4,"gpu":0,"back":12.3,"draw":3476,"dropped":88,"pending":0,"indirect":497,"n":81,"dt":5.203003,"rate":15.567933,"wait":0,"own":3135,"budget":3367,"shared":4722,"busy":90,"idle":6.9,"gpuWait":0,"heapWait":5.6,"refresh":12.6,"scanMB":29.5,"guard":5.6,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269128969,"fps":15.9,"ms":62.9,"prep":49,"copy":14.4,"tex":4.1,"gpu":0.3,"back":11.9,"draw":3444,"dropped":87,"pending":0,"indirect":488,"n":80,"dt":5.077082,"rate":15.757083,"wait":0,"own":3135,"budget":3358,"shared":4726,"busy":96,"idle":2.4,"gpuWait":0.3,"heapWait":4.6,"refresh":11.7,"scanMB":29.3,"guard":5.2,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269134083,"fps":14.5,"ms":69,"prep":52.3,"copy":15.7,"tex":4.4,"gpu":0.2,"back":12.1,"draw":3430,"dropped":97,"pending":0,"indirect":499,"n":76,"dt":5.113961,"rate":14.861279,"wait":0,"own":3135,"budget":3367,"shared":4729,"busy":88,"idle":8.5,"gpuWait":0.2,"heapWait":4.8,"refresh":12.4,"scanMB":29.5,"guard":5.6,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269139223,"fps":15.8,"ms":63.3,"prep":49.9,"copy":15.1,"tex":3.9,"gpu":0.5,"back":11.4,"draw":3438,"dropped":92,"pending":0,"indirect":499,"n":80,"dt":5.139964,"rate":15.564311,"wait":0,"own":3135,"budget":3367,"shared":4737,"busy":95,"idle":3.3,"gpuWait":0.5,"heapWait":5.5,"refresh":11.6,"scanMB":29.1,"guard":5.6,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269144407,"fps":14.8,"ms":67.5,"prep":51.1,"copy":14.9,"tex":4.3,"gpu":0,"back":11.6,"draw":3516,"dropped":88,"pending":0,"indirect":497,"n":76,"dt":5.183919,"rate":14.660723,"wait":0,"own":3135,"budget":3367,"shared":4737,"busy":91,"idle":6.4,"gpuWait":0,"heapWait":4.7,"refresh":11.7,"scanMB":29.7,"guard":5.5,"fills":0,"shaderFails":1,"ab":0},
    {"t":1797269149621,"fps":14.2,"ms":70.6,"prep":53.7,"copy":15.4,"tex":4.5,"gpu":0,"back":12.4,"draw":3421,"dropped":87,"pending":0,"indirect":485,"n":78,"dt":5.214138,"rate":14.959328,"wait":0,"own":3135,"budget":3367,"shared":4739,"busy":85,"idle":10.5,"gpuWait":0,"heapWait":5.5,"refresh":12.5,"scanMB":29.1,"guard":5.5,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269154774,"fps":15.5,"ms":64.7,"prep":48.3,"copy":14.4,"tex":3.9,"gpu":0.9,"back":11.7,"draw":3497,"dropped":87,"pending":0,"indirect":485,"n":76,"dt":5.152988,"rate":14.748724,"wait":0,"own":3135,"budget":3367,"shared":4729,"busy":93,"idle":4.2,"gpuWait":0.9,"heapWait":4,"refresh":11.6,"scanMB":29.4,"guard":5.6,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269159956,"fps":14.6,"ms":68.4,"prep":52.7,"copy":15.7,"tex":4.5,"gpu":0,"back":12.3,"draw":3444,"dropped":92,"pending":0,"indirect":499,"n":79,"dt":5.18189,"rate":15.245403,"wait":0,"own":3135,"budget":3367,"shared":4736,"busy":88,"idle":8.2,"gpuWait":0,"heapWait":4.9,"refresh":12.6,"scanMB":29.2,"guard":5.6,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269165141,"fps":15.5,"ms":64.4,"prep":48.9,"copy":14.5,"tex":4,"gpu":0.5,"back":11.5,"draw":3452,"dropped":88,"pending":0,"indirect":485,"n":82,"dt":5.185559,"rate":15.813146,"wait":0,"own":3135,"budget":3367,"shared":4736,"busy":94,"idle":4,"gpuWait":0.5,"heapWait":4.7,"refresh":11.3,"scanMB":29.3,"guard":5.3,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269170314,"fps":15.3,"ms":65.2,"prep":49,"copy":15.2,"tex":3.9,"gpu":1,"back":11.9,"draw":3500,"dropped":88,"pending":0,"indirect":485,"n":78,"dt":5.172316,"rate":15.080285,"wait":0,"own":3135,"budget":3367,"shared":4736,"busy":94,"idle":4.2,"gpuWait":1,"heapWait":4.3,"refresh":12,"scanMB":29.5,"guard":5.4,"fills":0,"shaderFails":1,"ab":0},
    {"t":1797269175498,"fps":15.3,"ms":65.3,"prep":48.5,"copy":13.9,"tex":4.2,"gpu":0,"back":11.4,"draw":3463,"dropped":88,"pending":0,"indirect":485,"n":77,"dt":5.184019,"rate":14.853341,"wait":0,"own":3135,"budget":3367,"shared":4733,"busy":92,"idle":5.3,"gpuWait":0,"heapWait":5,"refresh":11.1,"scanMB":29.3,"guard":5.6,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269180606,"fps":15.5,"ms":64.4,"prep":48.7,"copy":14.8,"tex":4.2,"gpu":2.3,"back":11.2,"draw":3496,"dropped":88,"pending":0,"indirect":485,"n":78,"dt":5.108379,"rate":15.269032,"wait":0,"own":3135,"budget":3367,"shared":4775,"busy":94,"idle":3.8,"gpuWait":2.3,"heapWait":4.5,"refresh":11.4,"scanMB":29.4,"guard":5.6,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269185799,"fps":16.1,"ms":62.3,"prep":49.6,"copy":15,"tex":3.7,"gpu":1.7,"back":11.6,"draw":3486,"dropped":93,"pending":0,"indirect":497,"n":81,"dt":5.192903,"rate":15.598212,"wait":0,"own":3135,"budget":3367,"shared":4762,"busy":98,"idle":1,"gpuWait":1.7,"heapWait":5.2,"refresh":11.6,"scanMB":29.3,"guard":5.4,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269191032,"fps":15.8,"ms":63.3,"prep":48.5,"copy":14.3,"tex":4,"gpu":1.3,"back":11.5,"draw":3523,"dropped":87,"pending":0,"indirect":485,"n":84,"dt":5.233114,"rate":16.051628,"wait":0,"own":3135,"budget":3367,"shared":4761,"busy":96,"idle":2.4,"gpuWait":1.3,"heapWait":5,"refresh":11.3,"scanMB":29.3,"guard":5.1,"fills":0,"shaderFails":1,"ab":0},
    {"t":1797269196159,"fps":15.4,"ms":64.7,"prep":50,"copy":14.8,"tex":4,"gpu":1,"back":11.5,"draw":3502,"dropped":87,"pending":0,"indirect":485,"n":81,"dt":5.127099,"rate":15.798408,"wait":0,"own":3135,"budget":3367,"shared":4756,"busy":95,"idle":3.3,"gpuWait":1,"heapWait":4.6,"refresh":11.6,"scanMB":29.3,"guard":5.1,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269201342,"fps":15.5,"ms":64.5,"prep":49.4,"copy":14.6,"tex":4,"gpu":0.5,"back":11.4,"draw":3540,"dropped":87,"pending":0,"indirect":503,"n":78,"dt":5.182977,"rate":15.049266,"wait":0,"own":3135,"budget":3367,"shared":4750,"busy":94,"idle":3.6,"gpuWait":0.5,"heapWait":5.2,"refresh":11.3,"scanMB":29.3,"guard":5.1,"fills":0,"shaderFails":1,"ab":1},
    {"t":1797269206561,"fps":15.3,"ms":65.5,"prep":49.4,"copy":14.6,"tex":4.1,"gpu":0.1,"back":11.5,"draw":3483,"dropped":89,"pending":0,"indirect":485,"n":79,"dt":5.218201,"rate":15.139317,"wait":0,"own":3135,"budget":3367,"shared":4745,"busy":93,"idle":4.5,"gpuWait":0.1,"heapWait":5.2,"refresh":11.8,"scanMB":29.4,"guard":5.4,"fills":0,"shaderFails":1,"ab":2},
    {"t":1797269211795,"fps":16.5,"ms":60.7,"prep":46.9,"copy":13.2,"tex":3.7,"gpu":3,"back":10.8,"draw":3439,"dropped":91,"pending":0,"indirect":476,"n":82,"dt":5.234034,"rate":15.666692,"wait":0.1,"own":3135,"budget":3367,"shared":4741,"busy":99,"idle":0.6,"gpuWait":3,"heapWait":4.9,"refresh":10.4,"scanMB":29.2,"guard":4.8,"fills":0,"shaderFails":1,"ab":3},
    {"t":1797269216996,"fps":15.9,"ms":63,"prep":47.9,"copy":13.7,"tex":3.8,"gpu":1.1,"back":11,"draw":3486,"dropped":88,"pending":0,"indirect":518,"n":82,"dt":5.200961,"rate":15.766317,"wait":0,"own":3135,"budget":3367,"shared":4746,"busy":96,"idle":2.6,"gpuWait":1.1,"heapWait":5.5,"refresh":10.9,"scanMB":29.4,"guard":5.3,"fills":0,"shaderFails":1,"ab":null}
  ]
];
// Real boat runs, intervals 31-79 (14 Dec 2026). Column order is stored with each numeric series.
function readColumns(labels,rows){
  const keys=labels.split(' ');
  return rows.map(row=>Object.fromEntries(keys.map((key,i)=>[key,row[i]])));
}
const boat14=readColumns(
  't fps rate ms at50 frameP90 frameMax within50 frameSamples prep copy tex back gpuWait busy idle prepIdle titleIdle scanMB fills texMiB texLimit texPct texFull texReleased texRemade texSlots texDue texDuePct texAge texAway hashPasses hashPieces comparePasses checked fetched fetchedPct uploadMB readbackMB fetchWait draw dropped directCS indirectCS indirectGraphics indirectRecorded indirectSkipped indirectPct indirect pending requestedGroups emptied shaderFails n dt', [
  [1797283507532,16.5,15.383747,60.7,2.531646,75.571,114.767,2,79,50.675443,15.813671,4.337468,12.208987,0.749114,91.527294,5.544304,5.121519,0.422785,29.4,0,603.324219,600,100.554036,158,14,0,18551,867,4.673603,400,298,290,517,67,12330,144,1.167883,32.1,8.7,5.6,3522.860759,88,1150.873418,351.632911,2974.949367,3326.582278,485,87.275626,485,0,29970,0,1,79,5.13529],
  [1797283512627,15,15.109727,66.8,1.298701,75.295,94.47,1,77,52.189481,16.198831,4.409091,12.371169,0.06026,90.39917,6.315584,6.042857,0.272727,29.4,0.07,603.128906,600,100.521484,154,7,0,18376,422,2.296474,28,212,285,495,67,12330,144,1.167883,32,8.7,5.6,3486.116883,88,1144.571429,351.818182,2963.662338,3315.480519,485,87.238456,485,0,32943,0,1,77,5.096055],
  [1797283517750,16.1,15.617911,62.2,1.25,71.421,108.139,1,80,49.665625,15.471375,4.17325,12.013875,0.519375,93.213614,4.3325,4.0725,0.26,29.4,0,603.050781,600,100.508464,160,4,5,17760,375,2.111486,1992,180,290,514,67,12319,144,1.168926,32.4,8.7,5.6,3508.575,88,1145.5,396.2,2975.7625,3371.9625,485,87.425338,485.15,0,31134,0,1,80,5.122324],
  [1797283522972,16.2,14.744744,61.9,1.298701,81.944,103.939,1,77,52.785584,16.101169,4.325455,12.375065,0.014545,88.552782,7.967532,7.461039,0.506494,29.4,0,602.898438,600,100.483073,154,5,0,19380,446,2.301342,697,160,289,516,67,12330,146,1.184104,32.4,8.8,5.6,3487.688312,90.896104,1145.636364,403.909091,2966.844156,3370.753247,492.090909,87.260917,492.051948,0,34382,0,1,77,5.2222],
  [1797283528145,13.6,15.077428,73.5,1.282051,77.989,90.827,1,78,51.918205,16.164744,4.412436,12.479744,0.542821,89.789237,6.760256,6.108974,0.651282,29.4,0,602.886719,600,100.48112,156,2,1,19596,270,1.377832,8,109,290,505,67,12330,144,1.167883,33.2,8.7,5.7,3489.384615,88,1146.717949,401.294872,2967.320513,3368.615385,485,87.414416,485,0,29089,0,1,78,5.173296],
  [1797283533291,15.5,15.550144,64.3,0,72.963,95.817,0,80,49.582125,15.362,4.34325,11.98475,0.151125,91.830803,5.27,4.31375,0.95625,29.3,0,630.457031,600,105.076172,158,8,86,17426,10094,57.92494,881,645,308,533,67,12304,144,1.170351,34,8.7,5.7,3490.7125,88,1148.2625,403.775,2964.0625,3367.8375,486.4375,87.379274,486.4,0,33793,0,1,80,5.144647],
  [1797283538434,14.7,15.361512,67.8,0,76.023,81.611,0,79,51.680253,15.992152,4.247595,12.494557,0.874177,91.596613,5.458228,5.324051,0.134177,29.6,0,618.9375,600,103.15625,158,56,2,19588,269,1.37329,864,660,293,498,67,12343,143,1.158551,32,8.6,5.8,3454.962025,88.468354,1141.911392,406.101266,2951.607595,3357.708861,483.544304,87.411809,483.582278,0,34867,0,1,79,5.142723],
  [1797283543529,14.8,14.714483,67.4,1.333333,80.656,93.11,1,75,53.3348,16.422133,4.281333,12.403067,0.062,87.354087,8.677333,8.044,0.633333,29.4,0,610.703125,600,101.783854,150,21,0,19595,735,3.750957,8,655,277,495,67,12331,144,1.167789,31.9,8.7,5.4,3464.96,88.6,1143.306667,405.866667,2957.426667,3363.293333,485,87.397011,485,0,30105,0,1,75,5.097019],
  [1797283548742,14.9,15.734424,67.1,2.439024,71.012,98.697,2,82,48.918902,14.885732,4.19878,12.012927,0.19878,93.179478,4.440244,4.22561,0.214634,29.6,0,610.699219,600,101.783203,164,1,0,20965,1439,6.863821,8,582,291,504,67,12330,142,1.151663,32.5,8.6,5.5,3469.073171,88.390244,1146.329268,410.939024,2959.646341,3370.585366,502.939024,87.015984,502.878049,0,33791,0,1,82,5.211503],
  [1797283553876,16,14.797735,62.3,1.315789,77.97,99.203,1,76,53.021711,16.347632,4.292368,12.431974,0.011184,87.845563,8.269737,7.919737,0.35,29.4,0,610.675781,600,101.779297,152,1,0,17590,614,3.49062,8,582,286,507,67,12330,144,1.167883,32.1,8.7,5.4,3446.565789,88,1140.789474,407.223684,2946.381579,3353.605263,505.986842,86.890147,506,0,28257,0,1,76,5.135921],
  [1797283559170,14.4,15.298959,69.4,1.234568,73.782,98.894,1,81,50.839136,15.83358,4.214074,12.200123,0.111728,90.624871,6.241975,6.02716,0.214815,29.4,0,610.683594,600,101.780599,162,8,10,19461,632,3.247521,8,582,289,506,67,12330,144,1.167883,32.8,8.7,5.3,3456.790123,88,1142.17284,407.901235,2951.283951,3359.185185,506,86.908777,506,0,31087,0,1,81,5.294478],
  [1797283564287,15.7,15.047597,63.7,1.298701,74.764,87.86,1,77,52.35,16.251169,4.39013,12.265714,0.197403,89.15602,7.402597,7.083117,0.319481,29.4,0,610.6875,600,101.78125,154,1,0,20153,53,0.262988,8,121,277,494,67,12330,145,1.175994,31.5,8.8,5.4,3454.233766,90.285714,1140.961039,404.584416,2949.987013,3354.571429,511.272727,86.774616,511.194805,0,27562,0,1,77,5.117096],
  [1797283569502,14.9,14.959933,67.1,0,82.781,115.723,0,78,52.407179,16.063846,4.303333,12.458462,0.240128,88.834846,7.571795,6.984615,0.587179,29.6,0,610.171875,600,101.695313,156,7,0,19951,467,2.340735,8,121,295,516,67,12342,146,1.182953,33.2,8.9,5.5,3472.012821,96.24359,1147.782051,406.25641,2958.294872,3364.551282,520,86.61364,520,0,35097,0,1,78,5.213927],
  [1797283574692,13.9,14.446708,71.8,1.333333,77.314,111.45,1,75,55.189333,16.861067,4.536667,12.7372,0.016667,85.590343,9.78,9.362667,0.417333,29.4,0,610.191406,600,101.698568,150,0,3,17944,226,1.259474,552,111,282,501,67,12330,144,1.167883,32.4,8.7,5.5,3441.013333,93.733333,1141.96,405.6,2947.693333,3353.293333,517.2,86.637362,517.186667,0,34422,0,1,75,5.191494],
  [1797283579908,15.2,15.530264,65.6,1.234568,74.137,91.166,1,81,50.698148,15.738765,4.30284,12.24037,0.161605,92.015332,5.220988,5.02716,0.193827,29.4,0,610.195313,600,101.699219,162,2,1,19616,698,3.55832,4414,111,292,506,68,12331,145,1.175898,32.3,8.7,5.2,3457.407407,88.209877,1142.037037,409.506173,2959.555556,3369.061728,506,86.942143,506,0,29942,0,1,81,5.215623],
  [1797283585074,16,15.677734,62.6,0,71.178,88.549,0,81,49.594444,15.519506,4.157037,12.186049,0.768519,92.952136,4.711111,4.465432,0.245679,29.4,0,610.183594,600,101.697266,162,2,0,18958,328,1.73014,264,110,296,517,67,12330,145,1.175994,33,8.8,5.6,3447.432099,88.197531,1141.45679,409.506173,2948.333333,3357.839506,497.444444,87.097074,497.493827,0,30431,0,1,81,5.166563],
  [1797283590209,16.7,15.384903,60,2.531646,75.397,93.57,2,79,51.461772,15.843038,4.328608,12.301139,2.092785,91.348033,5.755696,5.534177,0.221519,30.5,0,610.179688,600,101.696615,158,1,0,17372,506,2.912733,1555,107,299,494,67,12453,145,1.164378,31.2,8.8,5.7,3464.822785,88.35443,1140.759494,401.810127,2954.898734,3356.708861,485,87.37541,485,0,32013,0,1,79,5.134904],
  [1797283595318,16.4,15.656846,61.2,0,71.293,80.546,0,80,49.5355,15.30275,4.249625,12.068625,0.032,92.615742,4.7675,4.63125,0.13625,29.5,0,610.179688,600,101.696615,160,2,3,18476,470,2.543841,3230,103,282,498,67,12330,144,1.167883,31.3,8.7,5.8,3463.4375,88.2,1140.05,403.2,2954.0375,3357.2375,485,87.377147,485,0,33170,0,1,80,5.109586],
  [1797283600520,16.3,15.571907,61.5,0,73.202,84.623,0,81,50.00963,15.619136,4.216173,12.350741,0.175802,91.976729,5.046914,4.849383,0.197531,29.5,0,610.019531,600,101.669922,162,1,2,16414,879,5.355185,3278,101,282,501,67,12330,145,1.175994,31.7,8.8,5.6,3466.209877,92.617284,1142.37037,396.641975,2953.296296,3349.938272,495.54321,87.113624,495.506173,0,30716,0,1,81,5.201675],
  [1797283605698,15.3,14.868838,65.2,0,76.108,88.54,0,77,53.541948,16.212597,4.37974,12.574026,0.195325,88.20993,8.042857,7.7,0.342857,29.4,0,610.007813,600,101.667969,154,4,1,17153,773,4.5065,4275,116,289,504,67,12331,144,1.167789,32,8.7,5.9,3472.779221,94.155844,1146.181818,385.311688,2960.077922,3345.38961,496.636364,87.073581,496.506494,0,30760,0,1,77,5.178616],
  [1797283610891,14.2,15.41052,70.2,3.75,74.467,88.746,3,80,50.920875,15.671375,4.226375,12.188,2.155375,91.547183,5.44375,5.17625,0.2675,29.6,0,609.988281,600,101.664714,160,3,1,16464,338,2.052964,264,118,276,483,67,12354,144,1.165614,31.4,8.8,5.5,3475.05,88.2125,1143.425,378.1,2961.4625,3339.5625,485,87.318811,485,0,33994,0,1,80,5.191259],
  [1797283616029,16.5,16.148812,60.7,0,69.753,78.334,0,83,47.897229,14.817349,3.991084,11.94494,0.488554,95.212882,2.978313,2.820482,0.157831,29.5,0,609.984375,600,101.664063,166,1,2,16897,554,3.278689,264,103,286,502,67,12330,144,1.167883,30.9,8.7,5.8,3472.313253,88,1142.759036,359.554217,2959.60241,3319.156627,485,87.250788,485,0,32763,0,1,83,5.139697],
  [1797283621183,16.2,15.714098,61.7,1.234568,70.796,94.141,1,81,50.007901,15.555679,4.043086,12.141111,0.130123,92.850016,4.560494,4.282716,0.277778,29.4,0,609.796875,600,101.632813,162,1,0,19981,801,4.008808,4799,104,301,524,67,12331,146,1.184008,33.3,8.9,5.4,3462.740741,91.888889,1145.962963,339.716049,2952.901235,3292.617284,491.222222,87.01789,491.246914,0,28320,0,1,81,5.154607],
  [1797283626352,16.1,15.866523,62.3,2.439024,71.7,83.886,2,82,50.154878,15.62122,4.126341,12.347927,0.884512,94.198004,3.758537,3.619512,0.139024,29.6,0,609.765625,600,101.627604,164,7,0,18804,498,2.648373,8,104,303,528,67,12341,146,1.183048,33.4,8.8,5.5,3500.585366,89.170732,1155.329268,343.182927,2976.95122,3320.134146,487.390244,87.199288,487.341463,0,28316,0,1,82,5.168114],
  [1797283631591,16.3,15.839988,61.3,1.204819,70.628,92.692,1,83,49.222892,15.173855,4.163253,11.933976,0.070482,93.793171,3.984337,3.731325,0.253012,29.4,0,609.773438,600,101.628906,166,2,4,17740,111,0.625705,264,109,287,512,67,12330,145,1.175994,32.5,8.8,5.6,3463.024096,88.409639,1147.722892,343.289157,2949.951807,3293.240964,485,87.163339,485,0,34148,0,1,83,5.239903],
  [1797283636800,16.2,15.742695,61.8,2.439024,73.312,92.489,2,82,49.88561,15.492073,4.160122,12.151829,1.085,94.212273,3.904878,3.786585,0.118293,29.2,0,609.773438,600,101.628906,164,0,0,18021,225,1.248543,8,107,290,512,67,12309,144,1.169876,32.2,8.7,5.6,3504.45122,91.390244,1149.341463,345.231707,2976.231707,3321.463415,496.609756,86.993184,496.743902,0,33433,0,1,82,5.208765],
  [1797283641942,14.8,15.753051,67.5,3.703704,73.127,83.768,3,81,49.068272,15.368025,4.145062,12.131852,4.439877,94.202456,3.483951,3.292593,0.191358,29.4,0,609.839844,600,101.639974,162,7,1,22092,1054,4.770958,8,107,293,518,67,12330,148,1.200324,33.5,9,5.5,3498.987654,90.901235,1153.37037,346.259259,2978.555556,3324.814815,511.703704,86.66229,511.753086,0,32131,0,1,81,5.141861],
  [1797283647101,16,16.085826,62.5,1.204819,70.296,84.485,1,83,48.455181,14.724458,4.302892,11.942289,2.432169,97.008213,1.890361,1.810843,0.079518,29.4,0,609.867188,600,101.644531,166,0,7,20152,554,2.749107,8,105,284,504,67,12330,147,1.192214,32,8.9,5.7,3502,87.879518,1155.963855,348.13253,2981.048193,3329.180723,507.855422,86.764383,507.939759,0,31286,0,1,83,5.159822],
  [1797283652262,16.3,15.889613,61.2,0,71.358,89.712,0,82,49.525976,15.227927,4.127683,12.147683,1.950366,95.427279,2.903659,2.843902,0.059756,29.3,0,609.855469,600,101.642578,164,2,0,19617,908,4.628638,8,104,289,511,67,12320,145,1.176948,31.9,8.8,5.7,3506.414634,89.182927,1152.219512,340.695122,2980.853659,3321.54878,506,86.780051,506,0,26955,0,1,82,5.160604],
  [1797283657463,15.9,14.801726,63,1.298701,79.071,98.549,1,77,53.271558,16.398442,4.260779,12.747273,1.00013,89.933023,6.851948,6.52987,0.322078,29.5,0,609.746094,600,101.624349,154,4,2,20674,668,3.231112,8,106,283,499,67,12341,145,1.174945,31.7,8.8,5.7,3497.701299,88.207792,1152.012987,341.584416,2974.207792,3315.792208,506,86.760138,506,0,34177,0,1,77,5.202096],
  [1797283662623,15.6,14.536442,63.9,0,80.586,89.883,0,75,55.7512,17.209067,4.455333,12.779733,0.154267,87.166107,8.904,8.649333,0.254667,29.4,0,609.832031,600,101.638672,150,0,1,20085,858,4.271845,4241,106,284,506,67,12330,146,1.184104,32.2,8.8,5.8,3480.32,91.533333,1151.346667,341.2,2962.92,3304.12,513.653333,86.545735,513.613333,0,32278,0,1,75,5.159447],
  [1797283667773,16,15.92516,62.5,1.219512,69.763,99.753,1,82,49.107073,15.151585,4.122195,11.953415,0.277073,95.006009,3.209756,2.917073,0.292683,29.4,0,609.824219,600,101.63737,164,3,1,19256,423,2.196718,8,102,293,509,67,12330,145,1.175994,32.2,8.7,5.9,3469.146341,88.195122,1151.621951,340.195122,2956.487805,3296.682927,506,86.693605,506,0,29298,0,1,82,5.149085],
  [1797283673005,15,15.284067,66.9,1.25,74.94,84.598,1,80,51.82625,16.017375,4.3155,12.430875,0.278,90.781655,5.99625,5.71625,0.28,29.3,0,609.738281,600,101.623047,160,1,0,21558,680,3.154281,8,104,285,503,67,12319,143,1.160809,32.4,8.7,5.5,3465.5125,88.4,1154.2125,346.7875,2952.7,3299.4875,491.825,87.027579,491.75,0,30136,0,1,80,5.234209],
  [1797283678150,13.9,15.750827,72.2,1.234568,72.658,80.312,1,81,50.453827,15.391852,4.19,12.374691,0.679506,94.451535,3.51358,3.419753,0.093827,29.4,0,609.738281,600,101.623047,162,0,0,18879,322,1.705599,3066,105,287,497,67,12330,145,1.175994,32.9,8.7,5.6,3487.444444,87.82716,1149.358025,348.802469,2966.209877,3315.012346,485,87.236884,485,0,29325,0,1,81,5.142587],
  [1797283683340,15.4,14.833743,65,0,80.174,92.764,0,77,53.245195,16.666364,4.446753,12.624805,0.297143,89.377467,7.142857,6.835065,0.307792,29.3,0,609.558594,600,101.593099,154,1,2,18446,768,4.163504,4661,119,285,503,67,12308,146,1.18622,32.4,8.8,5.8,3496.831169,92.87013,1149.090909,353.909091,2969.142857,3323.051948,495.363636,87.026985,495.415584,0,31421,0,1,77,5.190868],
  [1797283688515,15,15.457049,66.8,0,71.489,81.501,0,80,51.2365,15.608375,4.223875,12.321875,0.4905,93.38617,4.38875,4.19625,0.1925,29.2,0,609.644531,600,101.607422,160,0,1,17933,845,4.711983,3170,117,291,506,67,12319,145,1.177044,32.6,8.8,5.4,3503.975,88.5875,1149.325,348.7875,2973.075,3321.8625,486.575,87.223763,486.6,0,31588,0,1,80,5.175632],
  [1797283693685,14.6,15.084263,68.3,0,75.267,86.381,0,78,53.211795,16.338718,4.372692,12.735385,0,90.599743,6.234615,6.035897,0.198718,29.4,0,609.53125,600,101.588542,156,6,0,16443,748,4.549048,3388,116,292,503,67,12330,145,1.175994,32.5,8.7,5.9,3506.384615,88.205128,1148.102564,344.897436,2970.307692,3315.205128,485,87.237531,485,0,31882,0,1,78,5.170952],
  [1797283698821,14.9,15.772625,67.2,0,69.656,87.374,0,81,50.11358,15.530617,4.212593,12.340741,1.012716,94.434025,3.45679,3.360494,0.096296,29.4,0,609.542969,600,101.590495,162,0,3,18287,699,3.822387,5496,117,290,506,68,12331,145,1.175898,32.7,8.8,5.7,3508.037037,88.209877,1149.851852,350.123457,2968.469136,3318.592593,485,87.248897,485,0,30410,0,1,81,5.13548],
  [1797283703937,16.6,16.02914,60.3,1.219512,71.312,76.963,1,82,48.603171,15.17878,4.022073,11.97378,1.642195,95.422854,3.019512,2.902439,0.117073,29.5,0,609.535156,600,101.589193,164,2,0,19158,716,3.737342,6341,119,302,515,67,12341,144,1.166842,32.1,8.7,5.4,3500.097561,88.256098,1151.865854,345.902439,2963.097561,3309,485,87.216658,485,0,29315,0,1,82,5.115683],
  [1797283709091,15.9,15.907902,62.9,0,68.707,76.459,0,82,49.493171,15.415122,4.204756,12.165122,0.275732,94.41518,3.573171,3.454878,0.118293,29.4,0,609.546875,600,101.591146,164,8,11,18129,232,1.279718,8,118,293,516,67,12330,144,1.167883,32.7,8.7,5.5,3467.902439,88.402439,1143.890244,361.695122,2950.841463,3312.536585,485,87.228563,485,0,33890,0,1,82,5.154671],
  [1797283714269,16.5,16.028773,60.6,0,70.92,76.263,0,83,48.860602,15.034458,4.190482,11.858313,0.783253,94.784943,3.216867,3.138554,0.078313,29.3,0,609.546875,600,101.591146,166,0,0,19609,1474,7.516956,6942,109,289,504,67,12309,143,1.161752,32,8.7,5.7,3468.39759,88.39759,1147.819277,400.771084,2950.421687,3351.192771,493.349398,87.167538,493.349398,0,27765,0,1,83,5.178188],
  [1797283719433,15.5,15.10021,64.5,0,74.43,79.506,0,78,51.644231,15.919231,4.114615,12.321538,0,90.012757,6.598718,6.34359,0.255128,29.5,0,609.546875,600,101.591146,156,1,1,18010,797,4.425319,3703,109,286,503,67,12334,144,1.167504,32.1,8.7,5.6,3479.987179,89.205128,1148.987179,410.512821,2959.435897,3369.948718,506,86.945132,506,0,32456,0,1,78,5.165491],
  [1797283724592,14.8,15.12312,67.7,1.282051,76.216,82.441,1,78,51.626282,15.917949,4.457051,12.426282,0.168205,91.205562,5.941026,5.784615,0.15641,29.4,0,609.558594,600,101.593099,156,0,1,20110,736,3.659871,8,119,292,514,67,12331,144,1.167789,33.3,8.7,5.3,3499.192308,94.820513,1151.589744,420.5,2963.692308,3384.192308,506,86.992931,506,0,29585,0,1,78,5.157666],
  [1797283729727,15.4,15.575636,65.1,0,71.828,101.193,0,80,49.73675,15.41175,4.1445,12.092125,0.708625,92.590128,4.71125,4.59375,0.1175,29.4,0,609.460938,600,101.576823,160,3,0,19465,514,2.640637,264,105,288,510,67,12334,145,1.175612,32.4,8.8,5.5,3476.525,87.8625,1148.4,422.4,2960.3875,3382.7875,506,86.988232,506,0,32564,0,1,80,5.136227],
  [1797283734848,15.7,15.62403,63.7,0,72.115,91.845,0,80,49.72925,15.643125,4.183375,12.038375,0.115625,92.587276,4.75125,4.5375,0.21375,29.6,0,609.457031,600,101.576172,160,1,0,18587,1062,5.713671,5556,105,293,509,67,12341,144,1.166842,32.3,8.8,5.7,3484.1125,91.275,1148.3375,419.3,2962.25,3381.55,513.175,86.823845,513.175,0,30064,0,1,80,5.120318],
  [1797283739940,14.8,14.335912,67.7,0,79.289,90.027,0,73,54.994795,16.966438,4.482466,12.814658,0,85.418701,10.131507,9.632877,0.49863,29.4,0,609.460938,600,101.576823,146,1,2,19759,197,0.997014,8,105,281,491,68,12335,144,1.16741,31.9,8.7,5.2,3480.068493,90.369863,1149,419.767123,2956.821918,3376.589041,508.876712,86.90307,508.876712,0,28621,0,1,73,5.092107],
  [1797283745137,15,15.198723,66.7,0,76.577,88.323,0,79,51.207848,16.015949,4.346456,12.276582,0.264684,90.610263,6.187342,5.988608,0.198734,29.4,0,609.464844,600,101.577474,158,0,1,20504,1352,6.593835,6974,105,306,526,67,12334,144,1.167504,33.9,8.7,5.5,3482.481013,89.202532,1149.278481,423.063291,2959.278481,3382.341772,506,86.986741,506,0,35429,0,1,79,5.197805],
  [1797283750285,16.4,15.539101,61.1,1.25,73.742,80.91,1,80,49.965,15.550625,4.21675,12.014375,0.268875,92.018624,5.0975,4.8275,0.27,29.5,0,609.457031,600,101.576172,160,2,0,19976,621,3.10873,264,106,296,523,67,12324,144,1.168452,33.4,8.7,5.7,3484.0125,89.675,1147.6,414.675,2963.5875,3378.2625,502.5875,87.049551,502.6,0,36149,0,1,80,5.148303],
  [1797283755346,14.8,16.00319,67.4,0,71.148,78.587,0,81,48.789877,15.273333,4.03284,11.930123,2.181111,95.213839,3.067901,2.97037,0.097531,29.4,0,609.460938,600,101.576823,162,0,1,20549,510,2.481873,8,101,302,516,67,12334,144,1.167504,33.3,8.8,5.5,3474.160494,89.419753,1146.62963,421.518519,2953.617284,3375.135802,485,87.435675,485,0,28903,0,1,81,5.061491]
]);
const boat13=readColumns(
  't fps rate ms at50 frameP90 frameMax within50 frameSamples prep copy tex back gpuWait wait busy idle prepIdle titleIdle first firstSubmit refresh heapWait guard scanMB fills own texMiB texLimit texPct texFull texReleased texRemade texSlots texDue texDuePct texAge texAway hashPasses hashPieces comparePasses checked fetched fetchedPct uploadMB readbackMB fetchWait budget shared draw dropped dropProfile profilePct dropCompiling dropOther directCS indirectCS indirectGraphics indirectRecorded indirectSkipped indirectPct indirect pending requestedGroups emptied clamps groupWaits reusedWait reusedClamp shaderFails n dt ab', [
  [1797280123783,14.9,14.487476,67.1,0,77.902,94.967,0,74,54.812297,16.884054,4.593919,13.046622,0.587162,0,87.996294,8.290541,7.418919,0.871622,0,0.7,13.475676,3.478378,5.7,30.9,3.33,3326,617.503906,600,102.917318,148,7,0,20935,196,0.936231,8,756,310,533,67,12321,146,1.184969,34.2,8.9,5.8,3362,5237,3530.364865,95,590.283784,99.830876,0,1,1157.972973,443.72973,3008.648649,3452.378378,494.851351,87.463325,494.878378,0,29015,0,170,837,0,0,1,74,5.10786,3],
  [1797280128940,14.8,14.7319,67.5,1.315789,77.909,108.01,1,76,53.746447,16.170395,4.452368,12.928026,1.255263,0,89.825689,6.976316,6.2,0.776316,0,0.9,13.022368,3.797368,5.9,30.7,0,3327,617.46875,600,102.911458,151,2,2,21274,300,1.410172,8,717,270,492,66,12308,145,1.178096,31.7,8.8,5.7,3359,5228,3507.671053,92.052632,576.855263,99.826946,0,1,1149.671053,431.789474,3009.131579,3440.921053,487.197368,87.597182,487.315789,0,32364,0,171,829,0,0,1,76,5.158873,0],
  [1797280134130,15.6,15.031126,64,3.846154,76.745,108.557,3,78,51.527308,15.866667,4.416923,12.362308,0.273462,0,90.605995,6.147436,5.330769,0.816667,0.2,0.9,12.783333,3.094872,5.5,29.7,0.38,3327,617.1875,600,102.864583,154,4,0,19115,1092,5.712791,8,684,258,462,66,12178,143,1.174249,29.5,8.7,5.5,3367,5229,3487.153846,89.974359,573.820513,99.828259,0,0.987179,1140.653846,421.641026,2982.5,3404.141026,485,87.52938,485,0,32466,0,169,826,0,0,1,78,5.189232,0],
  [1797280139262,15.5,14.811431,64.5,1.315789,78.025,96.108,1,76,53.296316,16.358816,4.255395,12.73,0.463289,0,90.775303,6.226316,5.830263,0.396053,0.1,0.8,13.197368,3.134211,5.8,30.9,0,3327,616.972656,600,102.828776,154,11,2,17371,313,1.801854,497,215,289,503,66,12320,146,1.185065,32.1,8.9,6,3359,5248,3550.723684,96,588.776316,99.828217,0,1.013158,1166.026316,387.75,3049.052632,3436.802632,493.842105,87.436104,493.868421,0,31467,0,172,840,0,0,1,76,5.131172,1],
  [1797280144463,15.4,15.378402,64.9,1.25,74.209,102.136,1,80,52.072,15.918,4.34,12.514,2.064,0,93.584323,4.1,3.46,0.64,0.1,0.7,12.76,3.66,6.1,30.6,0,3328,616.964844,600,102.827474,160,2,0,20108,997,4.958226,2177,169,293,512,66,12308,148,1.20247,32.7,9,5.3,3362,5235,3529.6,93,594.425,99.832053,0,1,1157.15,387.0875,3024.125,3411.2125,502.4125,87.162477,502.4,0,32937,0,173,834,0,0,1,80,5.202101,2],
  [1797280149670,14.4,14.213445,69.4,0,77.205,94.738,0,74,56.622568,16.893378,4.577568,13.41027,0.115541,0,87.185547,9.05,8.278378,0.771622,0,0.7,13.672973,4.164865,6.2,30.7,0,3328,616.953125,600,102.825521,148,10,6,20521,553,2.6948,8,143,284,500,66,12321,146,1.184969,32.3,8.8,5.8,3359,5221,3525.432432,86.405405,592.959459,99.831638,0,1,1157.567568,391.486486,3018.27027,3409.756757,506,87.077849,506,0,31395,0,173,837,0,0,1,74,5.206338,2],
  [1797280154905,15.9,15.279942,62.7,1.25,75.626,97.505,1,80,52.95,15.888,4.138,12.862,0.668,0,92.757126,4.64,3.8,0.84,0,0.6,12.78,3.82,5.8,30.7,0,3324,611.203125,600,101.867188,160,0,0,19838,414,2.086904,8,142,297,523,66,12308,145,1.178096,33.1,8.8,6.1,3359,5226,3509.2,86.4,591.4125,99.831199,0,1,1152.125,385.35,3002.2375,3387.5875,506,87.004273,506,0,30962,0,170,832,0,0,1,80,5.235622,3],
  [1797280160120,14.1,15.343103,70.8,1.25,76.935,95.667,1,80,50.872,15.30275,4.11625,12.825625,1.284,0,93.381474,4.34625,3.71625,0.63,0.1,0.7,12.3725,3.36125,5.5,30.9,0,3325,611.171875,600,101.861979,160,8,1,20146,671,3.330686,2430,139,286,510,66,12320,145,1.176948,32.5,8.8,6.1,3359,5226,3508.1625,86.35,591.375,99.831188,0,1,1153.6875,389.7625,3003.2875,3393.05,506,87.02248,506,0,28176,0,170,832,0,0,1,80,5.214069,0],
  [1797280165295,16.1,15.068326,62.2,0,77.963,91.281,0,78,52.290769,15.994487,4.259487,12.865385,1.469744,0,92.004267,5.491026,4.894872,0.596154,0,0.7,12.825641,3.171795,5.9,30.8,0,3325,609.664063,600,101.610677,156,30,5,19347,1173,6.062955,1016,130,308,522,66,12308,146,1.18622,33.1,8.9,5.3,3367,5235,3504,87.435897,592.320513,99.831457,0,1,1154.602564,391.102564,3005.25641,3396.358974,506,87.033484,506,0,32340,0,170,832,0,0,1,78,5.176421,1],
  [1797280170472,15.9,15.838362,63,0,71.338,90.587,0,82,49.463049,15.153171,4.291829,12.566341,3.902195,0,96.605342,2.164634,1.85,0.314634,0,0.6,11.996341,2.857317,5.6,30.5,0,3325,608.429688,600,101.404948,164,21,2,20212,369,1.825648,8,127,304,525,67,12298,148,1.203448,33.3,8.9,6.1,3342,5238,3503.54878,88.402439,593.256098,99.831722,0,1,1155.170732,391.512195,3005.609756,3397.121951,506,87.036019,505.890244,0,30350,0,171,832,0,0,1,82,5.177303,1],
  [1797280175736,13.9,14.817618,71.8,0,78.858,87.487,0,78,54.037821,16.302564,4.18359,13.164744,0.516923,0,89.977324,6.673077,6.10641,0.566667,0,0.7,13.197436,3.830769,6.2,30.7,0,3325,608.4375,600,101.40625,156,0,2,20649,472,2.285825,8,127,277,497,66,12296,147,1.195511,32.3,8.9,6,3359,5235,3490.166667,87.987179,591.564103,99.831242,0,1,1152.935897,388.961538,3000.602564,3389.564103,506,87.010867,505.897436,0,31095,0,170,829,0,0,1,78,5.264004,2],
  [1797280180925,16.2,15.02827,61.7,0,76.441,91.94,0,78,53.486795,16.213462,4.383974,12.917821,1.286923,0,91.237937,5.670513,5.248718,0.421795,0,0.6,13.166667,3.558974,6.3,30.9,0,3325,608.445313,600,101.407552,156,2,3,20213,370,1.830505,2727,128,303,514,66,12319,146,1.185161,32.2,8.8,5.7,3367,5229,3510.564103,87.538462,591.038462,99.831092,0,1,1153.230769,394.820513,3011.115385,3405.935897,504.384615,87.101195,504.474359,0,30384,0,171,832,0,0,1,78,5.190218,3],
  [1797280186057,14.8,15.199612,67.6,0,77.345,88.981,0,78,52.686282,16.369744,4.267821,12.991154,1.102949,0,92.803311,4.823077,4.455128,0.367949,0,0.6,13.337179,3.415385,6.4,30.7,0,3325,608.441406,600,101.406901,156,6,5,21723,1037,4.773742,326,137,290,512,66,12308,146,1.18622,32.9,8.8,6.2,3367,5238,3511.74359,89.717949,580.410256,99.828004,0,1,1152.717949,452.25641,3009.102564,3461.358974,491.641026,87.562838,491.589744,0,31756,0,171,833,0,0,1,78,5.13171,0],
  [1797280191191,14.7,15.38787,67.8,0,73.584,86.067,0,79,51.252405,15.882152,4.310127,12.727468,0.737215,0,93.398564,4.221519,3.878481,0.343038,0,0.6,12.707595,3.036709,5.8,30.7,0,3325,608.421875,600,101.403646,158,6,1,19505,140,0.717765,8,134,288,508,66,12308,146,1.18622,32.5,8.9,5.5,3367,5233,3522.316456,92.405063,590.670886,99.830987,0,1,1158.227848,461.708861,3014.113924,3475.822785,499,87.445981,499,0,29191,0,172,836,0,0,1,79,5.133914,0],
  [1797280196361,15.2,15.280822,65.9,0,71.714,93.478,0,79,51.65038,15.930633,4.115949,12.618354,0.494051,0,91.559294,5.465823,5.040506,0.425316,0,0.7,12.892405,3.616456,5.9,30.8,0,3325,608.410156,600,101.401693,158,3,0,20429,709,3.470557,1655,128,291,518,66,12297,146,1.187281,33.1,8.8,6.1,3367,5223,3495.607595,88.35443,575.924051,99.826667,0,1,1150.835443,462.632911,2994.367089,3457,487.303797,87.645379,487.278481,0,28264,0,167,832,0,0,1,79,5.169879,1],
  [1797280201541,15.1,15.446273,66.4,0,74.33,92.453,0,80,50.494,15.418,4.108,12.388,0.908,0,92.963683,4.72,4.14,0.58,0,0.9,12.5,3.12,5.7,30.9,0,3325,608.441406,600,101.406901,159,0,8,21471,650,3.027339,8,126,284,508,66,12320,144,1.168831,32.7,8.7,5.5,3354,5218,3490.6,87,571.0125,99.825179,0,1,1149.675,468.4,2993.5125,3461.9125,485,87.711914,485,0,28167,0,168,832,0,0,1,80,5.179243,2],
  [1797280206716,14.5,15.260236,69.1,0,73.714,97.038,0,79,50.500506,15.49481,4.022405,12.372658,1.387342,0,91.582536,5.574684,4.95443,0.620253,0,0.7,12.546835,3.097468,5.9,30.5,0,3325,608.417969,600,101.402995,158,8,3,21774,781,3.586847,8,132,282,502,66,12296,143,1.16298,32.1,8.7,5.7,3359,5216,3470.974684,86.848101,570.468354,99.825012,0,1,1149.620253,468.708861,2981.594937,3450.303797,485,87.675666,485.012658,0,34195,0,167,829,0,0,1,79,5.176853,3],
  [1797280211876,16.1,14.922981,62,0,74.669,106.866,0,77,53.250519,16.394026,4.583896,12.882857,0.671039,0,89.646535,6.935065,6.47013,0.464935,0,0.7,13.155844,3.263636,6,30.6,0,3325,608.40625,600,101.401042,154,6,3,19386,527,2.718457,264,125,292,509,66,12319,144,1.168926,32.2,8.7,5.7,3367,5217,3497.142857,88.701299,571.506494,99.825329,0,1,1152.12987,470.272727,2996.818182,3467.090909,485,87.728015,484.909091,0,33969,0,167,832,0,0,1,77,5.159827,3],
  [1797280216977,15.9,15.685801,63,0,70.428,90.776,0,80,49.61,15.438,4.138,12.44,0.616,0,93.970091,3.88,3.52,0.36,0,0.6,12.36,2.6,5.6,30.7,0,3325,608.4375,600,101.40625,160,1,9,20415,747,3.659074,5568,124,294,523,66,12308,146,1.18622,33,8.8,5.8,3367,5225,3489.8,87.4,571.2625,99.825255,0,1,1151.6375,465.8375,2992.9,3458.7375,485,87.702021,485,0,34569,0,168,832,0,0,1,80,5.100154,0],
  [1797280222069,15.8,15.316973,63.2,0,72.094,91.915,0,78,51.153462,15.909103,4.245769,12.612051,0.584615,0,92.364751,4.944872,4.617949,0.326923,0,0.7,12.865385,2.753846,6,30.7,0,3326,608.441406,600,101.406901,156,4,5,20206,852,4.216569,8,126,286,522,66,12297,145,1.179149,33.3,8.8,5.9,3359,5218,3489.371795,87.192308,571.128205,99.825214,0,1,1151,455.320513,2988.333333,3443.653846,485,87.654804,485,0,33678,0,168,832,0,0,1,78,5.09239,1],
  [1797280227154,15.9,15.92543,62.9,1.234568,70.131,84.165,1,81,48.762346,15.097778,4.112716,12.372099,2.292222,0,96.011185,2.525926,2.109877,0.416049,0,0.6,12.061728,2.895062,5.6,30.7,0,3326,608.441406,600,101.406901,162,4,1,21434,910,4.245591,3557,126,284,508,66,12308,145,1.178096,32.1,8.8,6.1,3367,5221,3491.395062,87.197531,571.197531,99.825235,0,1,1152.987654,455.111111,2991,3446.111111,485,87.662521,485,0,30510,0,171,834,0,0,1,81,5.086205,2],
  [1797280232267,15.7,15.255682,63.8,0,77.304,87.528,0,78,50.934231,15.815513,4.43641,12.824872,0.515513,0,91.996994,5.153846,4.683333,0.470513,0,0.6,12.691026,2.770513,6.1,30.7,0,3326,608.433594,600,101.405599,156,2,3,20979,218,1.039134,264,126,291,514,66,12308,146,1.18622,32.9,8.8,5.8,3367,5221,3509.730769,88.820513,572.820513,99.825729,0,1,1154.25641,445.24359,3003.525641,3448.769231,485,87.670858,485,0,30766,0,171,836,0,0,1,78,5.112849,2],
  [1797280237424,16.1,15.901717,62.1,0,70.224,84.968,0,82,48.751707,15.189024,4.077561,12.261585,1.899878,0,95.21552,2.857317,2.52561,0.331707,0,0.6,12.108537,2.639024,5.5,30.8,0,3326,608.433594,600,101.405599,164,5,5,20252,803,3.96504,5204,126,282,504,66,12329,145,1.176089,31.7,8.8,5.8,3367,5231,3499.426829,87.585366,571.756098,99.825406,0,1,1151.097561,432.560976,2995.45122,3428.012195,485,87.605456,485,0,30688,0,168,831,0,0,1,82,5.156676,3],
  [1797280242616,16.1,15.984516,62.1,0,70.335,84.712,0,83,48.877711,14.897108,4.023494,12.273614,2.07494,0,95.808322,2.468675,2.159036,0.309639,0,0.6,12.053012,2.660241,5.6,30.7,0,3326,608.414063,600,101.402344,166,5,0,20067,345,1.719241,2293,122,296,515,66,12309,146,1.186124,32.4,8.8,5.8,3367,5219,3504.072289,87.385542,571.542169,99.82534,0,1,1151.590361,399.361446,2997.481928,3396.843373,485,87.505936,485,0,28838,0,167,832,0,0,1,83,5.192525,0],
  [1797280247772,15.9,15.709871,62.9,1.234568,71.038,96.086,1,81,49.756914,15.264444,4.099383,12.535185,1.677531,0,94.950813,3.219753,2.785185,0.434568,0,0.6,12.359259,2.775309,5.6,30.8,0,3326,608.421875,600,101.403646,162,3,6,18737,287,1.531729,8,121,292,501,66,12308,145,1.178096,31.8,8.8,5.7,3367,5222,3507.925926,87.395062,571.432099,99.825307,0,1,1151.283951,381.037037,2999.666667,3380.703704,485,87.453772,485,0,31914,0,169,833,0,0,1,81,5.155994,1],
  [1797280252998,16.4,16.266567,61.1,0,69.731,95.044,0,85,47.452,14.666,4.068,12.036,7.084,0,97.79125,1.46,1.16,0.3,0.1,0.6,11.54,2.6,5.7,30.6,0,3326,608.359375,600,101.393229,170,5,1,18328,332,1.811436,3888,119,298,494,66,12297,145,1.179149,31.4,8.8,5.7,3367,5223,3518.6,88.8,574.011765,99.826091,0,1,1151.588235,378.258824,3005.458824,3383.717647,485,87.463546,485,0,27911,0,168,834,0,0,1,85,5.225442,1],
  [1797280258170,16.2,15.855681,61.8,1.219512,72.805,86.062,1,82,48.998415,15.122805,4.074634,12.666707,5.043171,0,96.034167,2.573171,2.390244,0.182927,0,0.6,11.993902,2.659756,5.9,30.6,0,3326,608.375,600,101.395833,164,4,8,16554,584,3.527848,8,119,301,516,66,12287,146,1.188248,32.6,8.8,5.8,3367,5237,3503.268293,89.792683,578.780488,99.827521,0,1,1154.573171,377.158537,2999.914634,3377.073171,490.121951,87.326164,490.097561,0,32122,0,169,833,0,0,1,82,5.171648,2],
  [1797280263405,16.2,16.269854,61.7,0,70.555,81.751,0,85,46.216,14.436,3.976,12.124,9.35,0,97.796248,1.26,1.06,0.2,0.1,0.6,11.24,2.9,5.7,31.9,0,3326,604.101563,600,100.683594,170,72,0,18566,392,2.111386,2397,121,300,481,66,12344,147,1.190862,30.8,8.9,5.5,3367,5229,3517.4,92.6,592.6,99.831536,0,1,1153.847059,383.647059,3007.894118,3391.541176,500.352941,87.143717,500.4,0,26822,0,170,832,0,0,1,85,5.224386,3],
  [1797280268605,16.2,16.120743,61.7,0,71.675,93.688,0,84,46.6725,14.39869,3.884643,11.966905,9.29,0,97.605278,1.467857,1.160714,0.307143,0,0.7,11.239286,3.079762,6,30.8,0,3326,604.074219,600,100.679036,168,5,0,19067,411,2.155557,8,122,304,503,66,12308,146,1.18622,32.2,8.8,5.4,3367,5244,3524.321429,88.559524,574.583333,99.826263,0,1,1150.547619,380.464286,3016.892857,3397.357143,488.011905,87.439754,488.154762,0,31387,0,171,832,0,0,1,84,5.210678,3],
  [1797280273884,16.2,16.094885,61.9,1.176471,70.555,94.403,1,85,47.632,14.764,4.048,12.152,6.25,0,97.797425,1.34,1.16,0.18,0.3,0.6,11.62,2.98,5.4,30.8,0,3326,603.90625,600,100.651042,170,7,10,18665,524,2.807394,8,122,311,530,66,12308,147,1.194345,33.4,8.9,5.7,3367,5231,3504.6,86.4,568.964706,99.824551,0,1,1149.964706,387.505882,3007.776471,3395.282353,484.788235,87.505685,484.6,0,28201,0,171,829,0,0,1,85,5.281181,0],
  [1797280279066,16.4,16.023525,60.9,0,70.915,89.657,0,83,48.731928,15.243373,3.940602,12.128434,4.787108,0,97.007304,1.831325,1.540964,0.290361,0,0.6,12.098795,2.9,5.7,30.6,0,3326,603.898438,600,100.64974,166,8,6,19937,302,1.514772,8,140,317,529,66,12287,146,1.188248,33.8,8.8,5.4,3367,5241,3531.433735,88.566265,580.493976,99.828029,0,1,1151.963855,445.86747,3021.638554,3467.506024,491.409639,87.587267,491.349398,0,32354,0,171,835,0,0,1,83,5.179884,1],
  [1797280284188,16,16.006362,62.7,0,70.813,99.228,0,82,47.875244,14.533902,4.051463,12.040854,5.818659,0,97.202362,1.74878,1.531707,0.217073,0.2,0.6,11.468293,2.857317,5.5,30.7,0,3326,603.882813,600,100.647135,164,10,7,20941,935,4.464925,5954,140,287,504,66,12319,146,1.185161,32.1,8.8,5.4,3367,5224,3507.109756,90.414634,585.146341,99.829394,0,1,1149.012195,451.52439,3006.621951,3458.146341,497.121951,87.431397,497.182927,0,33169,0,170,830,0,0,1,82,5.122963,2],
  [1797280289377,16.1,15.990423,62,0,70.052,81.299,0,83,48.15747,14.79,4.001807,12.177952,3.035663,0,97.198388,1.739759,1.526506,0.213253,0,0.6,11.926506,2.791566,5.3,30.6,0,3326,603.878906,600,100.646484,166,2,1,19039,820,4.306949,569,133,283,509,66,12308,147,1.194345,32.2,8.9,5.7,3359,5225,3503.843373,90.638554,585.686747,99.829551,0,1,1150.39759,461.975904,3006.722892,3468.698795,496.13253,87.486667,496.108434,0,33199,0,170,829,0,0,1,83,5.190607,2],
  [1797280294508,16,15.983792,62.6,0,69.704,86.572,0,82,48.721098,14.878049,4.018659,12.106463,4.654634,0,97.208224,1.589024,1.354878,0.234146,0,0.6,11.870732,3.309756,5.6,30.7,0,3326,603.878906,600,100.646484,164,10,10,19527,813,4.163466,2973,134,286,512,66,12319,148,1.201396,32.9,9,5.9,3367,5222,3511.707317,93.402439,591.426829,99.831203,0,1,1158.426829,469.109756,3015.853659,3484.963415,499,87.474785,499.036585,0,33096,0,173,834,0,0,1,82,5.130197,3],
  [1797280299640,15.8,15.781654,63.1,0,69.041,84.638,0,81,48.745679,15.019136,4.164568,12.19679,2.144568,0,95.79792,2.688889,2.377778,0.311111,0,0.6,12.07037,2.844444,5.4,30.8,0,3326,603.882813,600,100.647135,162,5,6,20983,232,1.105657,8,139,285,513,66,12308,146,1.18622,32.6,8.8,5.9,3367,5225,3513.259259,92.814815,590.691358,99.830993,0,1,1156.753086,470.975309,3011.061728,3482.037037,499,87.465578,499,0,27498,0,172,835,0,0,1,81,5.132542,0],
  [1797280304740,15.9,15.882605,62.7,1.234568,70.429,94.508,1,81,48.631358,14.752963,4.157901,12.140741,2.004691,0,96.410872,2.369136,2.051852,0.317284,0,0.6,11.775309,2.961728,5.3,30.8,0,3326,603.871094,600,100.645182,162,6,3,21620,882,4.079556,513,139,299,516,66,12297,146,1.187281,32.4,8.9,5.6,3367,5226,3518.54321,93.395062,593.061728,99.831667,0,1,1153.17284,463.061728,3008.691358,3471.753086,500.419753,87.401864,500.382716,0,30716,0,169,836,0,0,1,81,5.099919,1],
  [1797280309916,16,16.033195,62.5,0,70.719,85.578,0,83,48.168554,14.643253,3.877229,12.231807,4.89,0,97.010879,1.906024,1.596386,0.309639,0,0.6,11.654217,3.316867,5.3,31,0,3326,603.878906,600,100.646484,166,3,5,21295,931,4.371918,3283,131,306,517,66,12319,145,1.177044,32.4,8.8,5.7,3359,5223,3498.915663,91.409639,587.951807,99.830207,0,1,1146.650602,462.939759,3004.216867,3467.156627,497.614458,87.4491,497.650602,0,31142,0,168,829,0,0,1,83,5.17676,1],
  [1797280315115,16.2,16.157124,61.7,2.380952,69.688,92.933,2,84,47.479643,14.48119,3.90381,11.991548,5.639643,0,97.423952,1.561905,1.160714,0.40119,0,0.6,11.383333,3.140476,5.3,30.8,0,3326,603.882813,600,100.647135,168,6,7,19772,495,2.50354,4961,133,290,506,66,12308,145,1.178096,31.9,8.8,5.7,3367,5233,3503.714286,91.404762,589.607143,99.830683,0,1,1147.595238,462.369048,3007.440476,3469.809524,499.25,87.421453,499.202381,0,35165,0,169,832,0,0,1,84,5.198945,2],
  [1797280320250,14.8,15.577137,67.6,2.5,70.958,93.842,2,80,50.599125,15.60775,4.1695,12.510875,2.4155,0,94.417407,3.59875,3.2625,0.33625,0,0.7,12.53375,3.04,5.7,30.5,0,3326,603.503906,600,100.583984,160,3,1,19932,936,4.695966,8,130,293,513,66,12296,144,1.171113,33.2,8.7,6,3367,5222,3514.25,88.8625,580.5125,99.828035,0,1,1148.6625,454.95,3011.1375,3466.0875,492.7,87.55427,492.8375,0,30763,0,169,833,0,0,1,80,5.135732,3],
  [1797280325431,15.3,15.828619,65.3,0,70.323,95.685,0,82,49.459146,15.222317,4.289756,12.54622,4.039268,0,96.003039,2.593902,2.240244,0.353659,0.2,0.6,12.089024,2.819512,5.4,30.7,0,3326,603.507813,600,100.584635,164,1,2,19607,435,2.218595,8,130,291,518,66,12308,144,1.169971,33.3,8.7,6.2,3348,5223,3509.560976,86,569.987805,99.824865,0,1,1145.280488,440.182927,3005.804878,3445.987805,485,87.662134,484.878049,0,31559,0,169,832,0,0,1,82,5.18049,0],
  [1797280330605,15.8,15.463957,63.2,0,72.365,89.994,0,80,50.304125,15.42125,4.1195,12.548375,1.480875,0,93.172856,4.32875,3.97125,0.3575,0,0.7,12.4025,2.70875,5.6,30.7,0,3326,603.5,600,100.583333,160,2,0,19471,94,0.482769,3590,129,293,512,66,12308,146,1.18622,32.2,8.9,6.3,3367,5231,3522.4375,91.8,590.85,99.831038,0,1,1152.5875,438.425,3013.975,3452.4,498.9875,87.371841,499.1375,0,31325,0,170,837,0,0,1,80,5.17332,0],
  [1797280335783,16.6,16.03286,60.3,0,70.551,90.964,0,83,48.244578,14.898675,3.981566,12.223855,5.923253,0,96.41577,2.248193,1.89759,0.350602,0,0.7,11.793976,2.636145,5.4,30.8,0,3326,603.414063,600,100.56901,166,1,0,18656,272,1.457976,8,122,293,475,66,12308,145,1.178096,30.2,8.8,5.4,3367,5226,3505.590361,86.409639,569.361446,99.824673,0,1,1146.939759,428.373494,3006.903614,3435.277108,483.662651,87.658329,483.73494,0,28979,0,167,831,0,0,1,83,5.176868,1],
  [1797280340941,16,15.503765,62.4,0,72.829,99.511,0,80,50.238,15.26375,4.2155,12.43825,3.708875,0,94.442588,3.62875,3.35375,0.275,0.2,0.7,12.12,3.03875,5.9,30.6,0,3326,603.417969,600,100.569661,160,2,3,18566,246,1.325003,512,124,315,533,66,12287,145,1.180109,33.5,8.8,5.5,3367,5251,3530.575,91.4125,586.875,99.829896,0,1,1145.1625,426.575,3010.15,3436.725,496.9375,87.367053,497.05,0,31028,0,168,836,0,0,1,80,5.160037,2],
  [1797280346148,15,15.940733,66.6,0,71.813,81.229,0,83,48.133253,14.776988,3.947711,12.180241,6.763373,0,96.568395,2.125301,1.90241,0.222892,0,0.6,11.607229,3.096386,5.6,30.9,0,3326,603.417969,600,100.569661,166,4,4,18192,1038,5.705805,5449,126,290,503,66,12331,144,1.167789,32.5,8.7,5.7,3367,5217,3499.445783,87.638554,572.493976,99.82563,0,1,1139.433735,416.891566,3005.566265,3422.457831,486.650602,87.550854,486.746988,0,32223,0,167,830,0,0,1,83,5.206787,3],
  [1797280351331,16.2,15.436485,61.5,0,70.857,120.695,0,80,51.25525,15.624875,4.177625,12.399375,3.306,0,93.422923,4.20375,3.75125,0.4525,0.1,0.8,12.535,3.08875,5.6,30.6,0,3326,603.414063,600,100.56901,160,1,0,19161,767,4.002923,4051,124,284,487,66,12287,144,1.17197,31.1,8.8,5.4,3367,5229,3502.8625,90.15,584.3125,99.829151,0,1,1142.225,408.15,3006.25,3414.4,495.325,87.33095,495.325,0,33055,0,167,830,0,0,1,80,5.182527,3],
  [1797280356601,16.1,16.125847,62,1.176471,68.426,94.064,1,85,48.46,15.028,4.03,12.254,3.472,0,97.390755,1.46,1.26,0.2,0,0.6,11.92,2.9,5.4,30.7,0,3326,602.886719,600,100.48112,170,8,0,19101,888,4.648971,264,131,292,506,66,12309,145,1.178,32,8.8,5.9,3367,5216,3510.4,86.6,570.552941,99.825038,0,1,1142.517647,405.023529,3008.235294,3413.258824,485,87.558548,485,0,31726,0,169,833,0,0,1,85,5.271041,0],
  [1797280361841,16.6,16.222482,60.3,1.176471,70.805,82.343,1,85,48.252,14.942,4.086,12.338,3.46,0,97.793205,1.3,1.04,0.26,0.1,0.6,11.88,2.64,5.3,30.7,0,3326,602.328125,600,100.388021,170,2,1,18871,699,3.704096,8,128,312,500,66,12291,146,1.187861,32.1,8.8,5.5,3367,5227,3520,89,583.329412,99.828864,0,1,1146.776471,383.929412,3009.247059,3393.176471,494.094118,87.289433,494.2,0,35177,0,169,835,0,0,1,85,5.239642,1],
  [1797280367021,16.3,16.025988,61.4,0,70.764,80.073,0,83,49.48494,14.924337,4.099277,12.283133,3.550241,0,97.208212,1.925301,1.710843,0.214458,0,0.6,11.951807,2.9,5.5,30.8,0,3326,602.335938,600,100.389323,166,0,0,18260,222,1.215772,4181,124,290,485,66,12308,147,1.194345,30.7,8.9,5.6,3367,5227,3505.180723,88.578313,579.240964,99.827658,0,1,1147.313253,347.349398,3003.722892,3351.072289,490.759036,87.225909,490.903614,0,32447,0,169,831,0,0,1,83,5.179088,null],
  [1797280372207,16.2,15.616095,61.7,0,72.708,87.795,0,81,50.86284,15.307778,4.154568,12.641358,3.422469,0,95.229911,3.075309,2.858025,0.217284,0,0.6,12.344444,3.120988,5.7,30.8,0,3326,602.335938,600,100.389323,162,0,0,17064,729,4.272152,264,123,295,482,66,12319,146,1.185161,30.6,8.8,5.9,3367,5228,3510.246914,86.185185,569.469136,99.824706,0,1,1147.08642,347.419753,3008.666667,3356.08642,484.765432,87.3787,484.925926,0,33267,0,170,831,0,0,1,81,5.186956,null]
]);
const sensors14=readColumns(
  't util gpuUsed gpuTotal clock temp power', [
  [1797283507740,95,3430,4096,1905,75,46.78],
  [1797283511775,93,3432,4096,1905,75,46.51],
  [1797283517787,95,3429,4096,1905,75,46.79],
  [1797283523810,99,3443,4096,1905,76,48.37],
  [1797283527820,77,3436,4096,1905,75,43.08],
  [1797283533872,99,3433,4096,1897,76,49.68],
  [1797283537861,93,3430,4096,1897,76,48.27],
  [1797283543905,90,3440,4096,1897,75,46.13],
  [1797283547905,96,3438,4096,1897,76,48.15],
  [1797283553929,99,3440,4096,1897,76,48.58],
  [1797283560000,88,3440,4096,1897,75,47.5],
  [1797283563970,85,3440,4096,1897,76,47.4],
  [1797283569988,85,3432,4096,1897,75,45.96],
  [1797283574040,92,3440,4096,1897,75,45.32],
  [1797283580073,96,3435,4096,1897,76,46.44],
  [1797283586057,98,3432,4096,1897,76,47.61],
  [1797283590071,99,3440,4096,1897,76,49.03],
  [1797283596114,91,3441,4096,1897,76,48.01],
  [1797283600104,99,3441,4096,1897,76,47.68],
  [1797283606131,79,3436,4096,1897,76,46.38],
  [1797283610164,98,3437,4096,1897,77,49.26],
  [1797283616175,99,3432,4096,1897,77,48.85],
  [1797283620204,99,3422,4096,1897,77,48.97],
  [1797283626235,99,3398,4096,1897,77,49.42],
  [1797283632251,99,3382,4096,1897,77,48.5],
  [1797283636271,87,3382,4096,1897,77,47.12],
  [1797283642282,97,3382,4096,1897,76,46.88],
  [1797283646295,87,3382,4096,1897,77,47.61],
  [1797283652322,99,3382,4096,1897,77,49.26],
  [1797283658329,85,3441,4096,1897,77,47.44],
  [1797283662340,94,3441,4096,1897,77,47.47],
  [1797283668379,85,3441,4096,1897,77,47.75],
  [1797283672388,91,3441,4096,1897,76,45.95],
  [1797283678441,87,3429,4096,1897,76,44.18],
  [1797283682453,90,3429,4096,1897,76,46.92],
  [1797283688464,95,3430,4096,1897,77,46.8],
  [1797283694470,96,3410,4096,1897,77,46.76],
  [1797283698531,83,3403,4096,1897,77,47.85],
  [1797283704549,96,3381,4096,1897,77,49.33],
  [1797283708539,96,3381,4096,1897,77,48.23],
  [1797283714575,98,3382,4096,1897,77,48.23],
  [1797283718587,95,3382,4096,1897,78,48.36],
  [1797283724606,84,3437,4096,1897,76,45.82],
  [1797283730622,92,3439,4096,1897,77,42.58],
  [1797283734646,93,3432,4096,1897,77,48.03],
  [1797283740660,80,3440,4096,1897,77,47.92],
  [1797283744673,84,3441,4096,1897,76,46.39],
  [1797283750695,99,3440,4096,1897,77,49.22],
  [1797283754731,99,3432,4096,1897,77,48.1]
]);
// Dathi Build v17, 720p medium. Route 1–30, stationary 31–79.
const dathi17=readColumns(
  't fps rate ms at50 frameP90 frameMax within50 frameSamples prep copy tex back gpuWait own budget shared busy idle prepIdle titleIdle scanMB fills texMiB texLimit texPct texFull texReleased texRemade texSlots texDue texDuePct texAge texAway hashPasses hashPieces comparePasses checked fetched fetchedPct uploadMB readbackMB fetchWait draw dropped directCS indirectCS indirectGraphics indirectRecorded indirectSkipped indirectPct indirect pending requestedGroups emptied shaderFails n dt', [
    [1797290139457,6.7,5.949521,149.5,9.090909,304.441,779.529,3,33,65.578182,27.198788,4.263636,15.11697,1.680909,3019,3315,4880,47.728001,87.860606,22.515152,65.345455,29.6,1.71,626.480469,600,104.413411,64,412,25,18145,2524,13.910168,171,1204,240,523,109,12618,316,2.504359,34.8,19.1,5.7,5049.939394,137.060606,1207.969697,433.363636,4042.272727,4475.636364,489.30303,90.144834,489.272727,0,31990,0,0,33,5.546665],
    [1797290144938,9.8,7.296752,101.8,2.5,222.439,298.222,1,40,68.7995,24.7255,7.3085,14.93825,0.764,3021,3338,4897,51.210688,66.5275,24.6625,41.865,29.4,10,603.023438,600,100.503906,79,825,33,20201,722,3.57408,52,1323,268,505,80,12530,267,2.130886,31.8,16.8,5.3,3691.3,123.2,1216.025,414.175,2911.725,3325.9,523,86.411702,522.95,0,23430,0,0,40,5.481891],
    [1797290150303,7.8,9.320062,128.8,8,159.092,384.281,4,50,47.7186,15.1896,5.6374,11.8666,1.0932,2959,3273,4904,55.286125,47.98,12.296,35.684,26.7,12.88,625.199219,600,104.19987,95,372,88,19416,966,4.975278,166,1416,228,413,68,12189,257,2.108458,26.5,16.4,5.4,2838.94,179.34,1199.7,399.2,2215.84,2615.04,522.66,83.342576,522.7,0,20084,0,0,50,5.364771],
    [1797290155888,10.5,8.41633,95.3,4.255319,205.66,596.776,2,47,50.459362,17.234255,4.068298,13.016809,4.180426,2960,3314,4902,61.740175,45.638298,6.659574,38.978723,29.6,54.64,611.785156,600,101.964193,94,235,0,20051,706,3.521021,333,1047,247,440,69,12452,280,2.248635,27,17.9,5.1,3419.148936,125.021277,1226.297872,430.93617,2685.12766,3116.06383,520.042553,85.697818,520.042553,0,31894,0,0,47,5.584382],
    [1797290161330,9.4,10.287624,106.9,5.357143,144.968,287.042,3,56,47.089464,14.67625,5.002857,11.936786,3.207143,2962,3273,4893,66.41609,32.723214,8.357143,24.366071,30.3,1.7,600.082031,600,100.013672,112,532,31,18806,544,2.892694,8,897,236,486,95,12777,350,2.739297,32.4,21.8,4.8,3109.428571,135.321429,1228.785714,413.767857,2494.071429,2907.839286,527.142857,84.653694,527.214286,0,20050,0,0,56,5.443434],
    [1797290166859,8.8,9.588056,114.2,5.660377,185.45,281.937,3,53,50.385849,15.901509,4.678868,14.606226,0.958868,2963,3313,4875,63.846531,37.603774,10.184906,27.418868,29.7,9.33,628.058594,600,104.676432,102,408,74,18763,3462,18.451207,431,1076,244,452,61,12461,321,2.576037,29.7,20.9,5.7,3418.943396,134.924528,1236.849057,406.754717,2714.396226,3121.150943,518.037736,85.765021,518.09434,0,26224,0,0,53,5.527711],
    [1797290171978,11,13.871514,91.3,5.633803,101.432,213.035,4,71,48.159437,13.994366,3.879437,13.711831,2.656761,2965,3313,4759,82.353375,12.649296,5.41831,7.230986,29.4,19.82,606.4375,600,101.072917,142,350,4,20129,999,4.962989,8,799,248,422,61,12408,229,1.845583,27.9,14.9,5,2510.028169,131.169014,1224.197183,406.633803,1978.704225,2385.338028,506,82.499452,506.028169,0,21551,0,0,71,5.118403],
    [1797290177106,16.7,14.425446,59.8,13.513514,97.388,192.146,10,74,46.979865,13.41027,3.838108,13.653784,2.565811,3030,3326,4687,82.962814,11.677027,5.197297,6.47973,28.8,19.18,606.09375,600,101.015625,144,453,28,15668,399,2.546592,8,775,310,497,61,12306,277,2.250935,32.1,17.9,5.7,2099.959459,121.459459,1181.108108,395.5,1585.216216,1980.716216,506,79.65188,505.878378,0,11506,0,0,74,5.129824],
    [1797290182277,14.5,13.150782,69.1,2.941176,116.801,258.737,2,68,50.674118,14.436471,4.723824,15.030882,3.399706,3031,3313,4738,79.271574,15.723529,5.691176,10.032353,30.5,35.8,611.023438,600,101.83724,136,359,85,19229,1273,6.620209,619,785,289,520,78,12633,317,2.509301,32,20.5,6.4,2309.088235,129.073529,1215.632353,386.794118,1773.058824,2159.852941,506,81.019208,505.911765,0,21508,0,0,68,5.170795],
    [1797290187428,14.6,13.397894,68.3,4.347826,93.681,276.734,3,69,50.159565,15.026812,4.342754,14.737246,4.226232,3032,3313,4798,86.579991,10.16087,4.208696,5.952174,29.1,11.8,630.898438,600,105.14974,134,203,70,18960,1252,6.603376,623,1071,267,488,78,12450,314,2.522088,30.4,20.3,5.9,3380.594203,138.231884,1152.304348,389.942029,2760.362319,3150.304348,506,86.160889,506,0,28960,0,0,69,5.150063],
    [1797290192862,11.4,12.881642,88,7.142857,95.416,364.161,5,70,49.886571,14.981714,4.282571,14.207429,2.454286,3033,3313,4811,76.425752,18.297143,6.951429,11.345714,29.8,3.71,625.015625,600,104.169271,142,77,0,20283,902,4.447074,24,947,278,483,66,12471,286,2.293321,31.5,18.5,5.6,2718.285714,120.285714,1211.4,407.414286,2176.328571,2583.742857,506,83.623233,505.714286,0,21451,0,0,70,5.43409],
    [1797290198337,6.2,8.215436,161.1,6.666667,271.453,541.202,3,45,54.187333,16.553333,6.661778,13.163556,0.245333,3040,3314,4886,52.511837,57.808889,11.682222,46.126667,27.7,1.43,621.792969,600,103.632161,88,42,1,18677,1355,7.254912,8,690,214,375,64,12443,246,1.977015,24.9,16,3.7,3095.533333,126.644444,1192.2,403.755556,2530.688889,2934.444444,506.111111,85.289843,506.088889,0,25050,0,0,45,5.477494],
    [1797290203701,10.3,11.37531,97,3.278689,139.344,209.303,2,61,55.18541,17.403115,4.599672,14.842787,2.665082,3040,3330,4857,83.757468,14.22459,6.132787,8.091803,29.8,0.36,614.652344,600,102.442057,124,28,0,17579,592,3.367655,8,634,293,588,96,12477,307,2.460527,38,19,7.6,3825.327869,130.311475,1224.918033,401.04918,3011.04918,3412.098361,506,87.085572,506.032787,0,35555,0,0,61,5.362491],
    [1797290208983,9.9,10.411479,101.2,0,119.478,181.896,0,55,65.724,20.858,5.458,17.248,0.526,3041,3351,4794,88.029394,11.58,9.02,2.56,29.5,0,611.171875,600,101.861979,110,25,0,16013,337,2.10454,804,617,263,543,99,12500,311,2.488,34.4,19.1,6.3,4792,124.8,1226.963636,392.654545,3656.4,4049.054545,506,88.891461,506,0,34085,0,0,55,5.282631],
    [1797290214183,13.6,11.345892,73.3,10.169492,145.616,175.421,6,59,48.682373,15.027119,4.160678,13.977966,2.028814,3041,3313,4852,82.185411,15.542373,6.761017,8.781356,30.4,4.64,611.105469,600,101.850911,119,10,0,17686,855,4.834332,1015,426,282,474,63,12474,292,2.340869,30.5,19,5.6,3645.169492,157.830508,1234.254237,405.101695,2789.254237,3194.355932,497.271186,86.529756,497.305085,0,19991,0,0,59,5.20012],
    [1797290219378,9.7,11.741811,103.2,4.918033,127.532,202.668,3,61,53.650984,16.676066,4.70918,14.785082,0.973934,3042,3314,4844,78.552731,18.052459,8.896721,9.155738,30,0.9,607.886719,600,101.314453,122,71,0,19310,758,3.925427,264,343,252,486,88,12480,289,2.315705,31.8,18.3,6,3918.672131,151.639344,1222.557377,407.409836,3074.065574,3481.47541,493.081967,87.594041,493.163934,0,28829,0,0,61,5.19511],
    [1797290224537,8.8,11.050636,113.6,8.77193,140.144,321.029,5,57,48.960175,14.928246,4.754912,13.367018,2.236316,3048,3278,4904,69.142189,27.824561,11.126316,16.698246,29.8,9.11,611.132813,600,101.855469,115,4,0,17005,433,2.54631,1,199,279,551,98,12514,252,2.013745,35.2,15.4,6.7,3316.45614,118.649123,1169.210526,369.877193,2702.526316,3072.403509,486.578947,86.328144,486.596491,0,35363,0,0,57,5.158074],
    [1797290229793,10.2,10.462754,98,0,112.672,159.862,0,55,69.820182,23.365273,5.929273,17.383091,0.696,3049,3313,4815,86.570166,12.654545,10.934545,1.72,32.1,0,610.757813,600,101.792969,111,24,1,18239,1355,7.429135,1032,205,272,527,80,12741,283,2.221176,34.5,18.1,6.6,4483.672727,111.236364,1222.418182,400.818182,3506.6,3907.418182,475.363636,89.153838,475.345455,0,43560,0,0,55,5.256742],
    [1797290235131,10.3,10.864461,96.6,1.724138,142.511,198.126,1,58,60.788793,19.288793,6.358103,15.148276,3.193966,3055,3316,4821,79.126961,18.953448,10.27069,8.682759,30.3,2.36,610.339844,600,101.723307,116,65,0,16964,687,4.049752,8,139,279,513,74,14299,396,2.769424,33.7,25.3,7.1,3557.189655,175.327586,1151.12069,391.827586,2930.810345,3322.637931,484.068966,87.283787,484.103448,0,36611,0,0,58,5.338507],
    [1797290240763,10.4,8.345148,96,2.12766,194.41,499.87,1,47,65.035106,21.383191,5.952766,17.01383,2.239787,3058,3326,4871,63.301746,43.808511,15.202128,28.606383,29.7,8.55,609.917969,600,101.652995,94,6,0,15748,614,3.898908,1162,134,308,638,107,15383,347,2.255737,38.7,21.3,6.3,4486.404255,126.276596,1227.106383,411.510638,3578.212766,3989.723404,500.574468,88.852088,500.617021,0,33213,0,0,47,5.632015],
    [1797290245994,14.6,11.281071,68.4,10.169492,129.27,293.547,6,59,54.067458,15.131186,7.915763,11.374915,9.061356,3051,3338,4860,80.692355,17.174576,8.101695,9.072881,29,24.6,610.175781,600,101.695964,121,18,3,17722,987,5.569349,8,224,257,405,68,15119,113,0.747404,25.2,7.2,5,2880.101695,103.525424,1191.491525,387.830508,2301.372881,2689.20339,490.610169,84.571103,490.59322,0,22067,0,0,59,5.23],
    [1797290251403,15.6,12.199319,64.2,7.575758,125.662,310.93,5,66,48.141061,13.111515,5.152879,12.408333,6.142879,3066,3342,4682,73.645477,21.7,7.9,13.8,30.7,9.31,604.203125,600,100.700521,130,417,77,16738,716,4.277691,8,410,262,399,68,21893,172,0.785639,25.7,11.1,6.8,1894.075758,146.439394,953.030303,372.863636,1384.545455,1757.409091,419.651515,80.72394,419.484848,0,9344,0,0,66,5.410138],
    [1797290256553,7.8,11.072779,128.3,3.508772,107.116,457.424,2,57,46.37807,13.154211,4.350175,13.730175,15.209825,3082,3338,4683,72.789973,24.561404,5.807018,18.754386,27.2,12.5,619.847656,600,103.307943,112,387,48,15415,405,2.627311,65,528,210,329,56,14916,297,1.99115,22,19.3,5,1780.122807,136.403509,884.719298,335.701754,1281.245614,1616.947368,423.385965,79.249177,423.508772,0,9550,0,0,57,5.147759],
    [1797290261854,7.9,9.238361,126.7,12.244898,223.735,527.122,6,49,42.969184,12.062041,2.66551,14.496735,5.957959,3087,3338,4780,57.68461,45.773469,8.436735,37.336735,25.9,3.12,610.070313,600,101.678385,98,381,67,15627,1113,7.122288,8,434,194,293,73,26346,250,0.948911,18.7,16.2,7,1847.897959,133.897959,786.428571,380.142857,1299.918367,1680.061224,326.387755,83.733065,326.632653,0,10172,0,0,49,5.303971],
    [1797290267382,4.3,5.968281,233.1,6.060606,276.667,624.282,2,33,47.391212,14.760303,6.417576,12.805152,3.415758,3086,3367,4903,41.137459,98.533333,12.284848,86.248485,31.9,0,607.253906,600,101.208984,62,555,70,17783,876,4.926053,1401,681,190,363,81,13004,234,1.799446,24.6,14.6,3.9,3136.212121,232.242424,894.060606,362,2410.757576,2772.757576,373.424242,88.130875,373.575758,0,29701,0,0,33,5.52923],
    [1797290272622,7.9,8.970762,126.5,19.148936,197.612,518.612,9,47,41.431277,11.505319,6.96383,8.482128,0.274468,3081,3338,4818,36.696623,70.702128,16.582979,54.119149,29.3,1.25,627.148438,600,104.52474,94,317,69,18750,369,1.968,15,723,260,428,66,12240,239,1.952614,29.2,14.9,5.4,1817.297872,160.765957,818.404255,340.808511,1546.255319,1887.06383,435.787234,81.239123,435.638298,0,15444,0,0,47,5.239243],
    [1797290277930,9.6,11.490544,104.7,9.836066,124.47,403.128,6,61,45.840492,13.608689,4.890164,11.593115,0.393115,3097,3338,4772,63.029532,31.962295,11.780328,20.181967,29,2.8,604.132813,600,100.688802,124,598,1,18564,839,4.5195,1665,477,220,402,68,12332,159,1.289329,26.5,9.6,4.7,3229.52459,120.491803,1093.803279,389.885246,2762.245902,3152.131148,499.163934,86.329126,499.213115,0,23860,0,0,61,5.308713],
    [1797290283192,16.5,14.824408,60.8,6.410256,87.563,188.091,5,78,49.73359,14.179231,4.486026,12.060897,2.923718,3097,3338,4711,88.951255,7.524359,4.280769,3.24359,29.4,5.12,609.808594,600,101.634766,154,609,96,19540,518,2.650972,8,525,291,501,67,12320,145,1.176948,32.1,8.8,5.3,3524.807692,102.769231,1153.423077,431.038462,2992.230769,3423.269231,500.474359,87.244978,500.525641,0,26959,0,0,78,5.261593],
    [1797290288402,16.2,16.125701,61.6,4.761905,73.302,108.691,4,84,48.05369,14.54369,4.102143,11.983095,5.064762,3097,3342,4707,95.767514,2.590476,2.358333,0.232143,29.5,4.71,604.566406,600,100.761068,168,56,9,19240,83,0.431393,66,498,306,508,67,12319,146,1.185161,32.2,8.8,5.5,3458.72619,100.392857,1151.071429,428.928571,2962.630952,3391.559524,495.297619,87.257118,495.178571,0,31301,0,0,84,5.209076],
    [1797290293530,15.9,15.596202,62.8,3.75,75.421,107.777,3,80,49.812,14.9115,4.385375,12.29675,2.334875,3098,3338,4695,92.793776,4.62875,3.90375,0.725,29.4,0.5,604.585938,600,100.764323,160,6,1,20395,566,2.77519,8,473,300,519,68,12331,148,1.200227,33.2,9,5.6,3485.675,104.475,1165.0625,434.7125,2970.1125,3404.825,499,87.217665,498.85,0,30053,0,0,80,5.129454],
    [1797290298681,16.3,16.111918,61.4,2.409639,71.279,100.228,2,83,48.798554,14.151807,4.22253,12.189277,4.028554,3098,3338,4691,96.037209,2.489157,2.314458,0.174699,29.6,0.06,604.382813,600,100.730469,166,18,0,18720,257,1.372863,2810,324,296,511,67,12341,146,1.183048,32.4,8.9,5.7,3495.60241,102.433735,1161.228916,431.795181,2974.506024,3406.301205,505.373494,87.08038,505.349398,0,29860,0,0,83,5.151466],
    [1797290303826,14,15.359033,71.5,2.531646,76.584,162.51,2,79,50.407848,14.935696,4.192532,12.073418,1.292405,3098,3338,4712,91.042715,5.898734,4.126582,1.772152,29.4,0,604.367188,600,100.727865,158,5,8,20325,338,1.662977,2069,278,297,513,67,12330,144,1.167883,32.6,8.7,5.7,3455.708861,104.607595,1154.658228,424.012658,2958.303797,3382.316456,494.911392,87.235432,494.746835,0,31681,0,0,79,5.143553],
    [1797290308957,16.3,16.567421,61.2,3.529412,69.591,85.065,3,85,47.446,13.938,4.084,11.83,6.566,3098,3338,4700,97.989314,1.14,1.06,0.08,29.5,2.82,604.363281,600,100.727214,170,2,1,17802,500,2.808673,573,104,299,493,67,12330,144,1.167883,31.8,8.7,5.7,3460,99.6,1150.317647,422.2,2958.658824,3380.858824,493.4,87.264661,493.4,0,28830,0,0,85,5.130551],
    [1797290314114,15.3,15.508111,65.2,5,73.883,100.788,4,80,50.942625,14.98425,4.221,12.921,1.400375,3098,3338,4686,92.624216,4.79,4.45375,0.33625,29.1,0,604.277344,600,100.712891,160,1,0,19040,153,0.803571,264,93,270,487,67,12308,146,1.18622,31.3,8.8,5.5,3468.525,99.2,1153.5875,423.5375,2966.325,3389.8625,497.25,87.207728,497.3875,0,29341,0,0,80,5.158591],
    [1797290319302,16.7,16.383887,60,3.529412,71.166,90.04,3,85,46.914,13.766,4.27,11.856,4.984,3098,3299,4716,97.374995,1.6,1.4,0.2,29.3,0,604.285156,600,100.714193,170,1,3,17983,333,1.851749,794,80,298,497,67,12309,148,1.202372,31.8,8.9,5.4,3503,92,1157.682353,421.623529,2983.082353,3404.705882,491.952941,87.375006,492,0,33609,0,0,85,5.188024],
    [1797290324516,16.4,15.343086,61.1,6.25,81.277,136.812,5,80,49.036875,14.31925,4.295125,12.166,5.960125,3095,3338,4708,91.687067,5.4225,4.115,1.3075,29.3,0,629.296875,600,104.882813,158,4,70,20797,1029,4.947829,2261,550,287,512,67,12319,147,1.193279,32.1,8.9,5.5,3506.275,98.425,1152.1875,412.3,2982.475,3394.775,497.5625,87.216872,497.6625,0,28837,0,0,80,5.214075],
    [1797290329633,15,15.834065,66.7,1.234568,71.388,81.186,1,81,50.200247,14.560494,4.159259,12.608025,4.435062,3031,3330,4702,94.389968,3.488889,3.390123,0.098765,29.6,0,619.144531,600,103.190755,162,25,0,19696,782,3.970349,955,543,280,496,67,12342,149,1.20726,32,9,6,3488.45679,100.567901,1151.938272,407.962963,2969.802469,3377.765432,499,87.128445,499,0,28375,0,0,81,5.115553],
    [1797290334784,16,16.10675,62.4,1.204819,69.767,84.485,1,83,49.253012,14.213253,4.046265,12.474458,3.264458,3031,3313,4717,96.418757,2.293976,2.233735,0.060241,29.4,0,618.898438,600,103.14974,166,7,1,19481,39,0.200195,0,505,277,497,67,12330,148,1.200324,31.5,9,6.3,3517.325301,99.626506,1154.590361,412.036145,2990.253012,3402.289157,499,87.209356,499,0,30286,0,0,83,5.153119],
    [1797290339932,15.7,15.929859,63.5,3.658537,71.836,85.648,3,82,49.239878,14.377561,4.18878,12.130244,3.556951,3031,3313,4706,95.63451,2.747561,2.689024,0.058537,29.6,0,618.894531,600,103.149089,164,2,1,20773,377,1.814856,8,500,284,494,67,12353,147,1.189994,31.4,8.9,5.7,3510.878049,101.02439,1155.304878,412.963415,2986.487805,3399.45122,499,87.200045,499,0,29090,0,0,82,5.147566],
    [1797290345154,16.4,15.893106,60.8,3.614458,71.644,95.166,3,83,49.359639,14.253614,4.302771,12.337349,3.246988,3031,3313,4698,94.980154,3.184337,2.960241,0.224096,30.4,0,618.859375,600,103.143229,166,3,0,18785,337,1.793985,3386,500,289,502,67,12453,148,1.188469,31.7,8.9,5.8,3473.048193,102.674699,1154.036145,421.722892,2975.626506,3397.349398,499,87.19314,499,0,29593,0,0,83,5.22239],
    [1797290350305,16.7,16.50142,59.9,1.176471,68.16,79.562,1,85,46.508,13.516,3.868,11.86,6.574,3031,3274,4709,97.990706,1.2,1.12,0.08,29.5,0,618.699219,600,103.116536,170,2,3,17849,445,2.493137,8,71,313,517,67,12320,146,1.185065,33.1,8.8,5.3,3498.2,94.8,1151.941176,427.341176,2984.435294,3411.776471,500.352941,87.210215,500.4,0,30817,0,0,85,5.151072],
    [1797290355430,14.7,15.806109,67.9,1.234568,72.227,91.734,1,81,50.444938,14.550864,4.203333,12.58284,4.362099,3031,3326,4683,94.809239,3.298765,3.111111,0.187654,29.4,0,617.585938,600,102.93099,162,17,1,18833,742,3.939893,4516,71,278,499,67,12330,146,1.184104,32.4,8.8,6.1,3482.308642,94.580247,1149.580247,423.246914,2976.679012,3399.925926,499,87.201603,499.17284,0,31255,0,0,81,5.124601],
    [1797290360618,14.9,15.420521,66.9,2.5,77.244,104.212,2,80,52.1005,15.08725,4.365875,12.668125,1.91575,3031,3314,4682,92.975269,4.6475,4.3825,0.265,29.6,0,617.523438,600,102.920573,160,1,5,19181,657,3.425265,264,70,270,484,67,12342,145,1.17485,30.9,8.8,5.9,3492.65,94.2125,1149.6875,427.95,2981.0375,3408.9875,499,87.23128,498.8375,0,33270,0,0,80,5.187892],
    [1797290365889,15.1,15.554702,66,1.219512,72.434,102.179,1,82,51.91378,15.215488,4.263171,12.484146,1.862927,3031,3313,4674,93.393699,4.321951,4.223171,0.09878,29.4,0,617.527344,600,102.921224,164,3,4,19444,273,1.404032,8,70,277,492,67,12330,145,1.175994,31.6,8.8,6,3469.353659,94.987805,1148.02439,431.04878,2972.841463,3403.890244,497.597561,87.245954,497.634146,0,29533,0,0,82,5.271718],
    [1797290370975,15.6,15.728628,64,2.5,70.956,109.345,2,80,51.279375,15.072,4.163875,12.603375,1.966125,3031,3313,4692,93.80574,3.99625,3.8225,0.17375,29.6,0,617.527344,600,102.921224,160,0,0,20312,1209,5.952147,1532,70,279,483,67,12353,145,1.173804,31.6,8.8,5.7,3459.325,92.025,1150.0375,433.475,2966.6125,3400.0875,490.775,87.386473,490.825,0,28591,0,0,80,5.086267],
    [1797290376093,13.1,15.050491,76.2,0,78.898,100.661,0,77,54.515974,15.842857,4.232078,12.827143,1.877013,3031,3335,4701,90.715536,6.220779,5.872727,0.348052,29.5,0,617.511719,600,102.91862,154,4,0,17395,883,5.076171,8,70,262,472,67,12343,145,1.174755,31.4,8.8,5.7,3472.974026,102.766234,1155.415584,420.428571,2971.935065,3392.363636,499,87.176732,499.207792,0,29242,0,0,77,5.116112],
    [1797290381226,15.8,15.187945,63.4,1.282051,77.921,92.206,1,78,53.856282,15.707821,4.381538,12.789487,1.839615,3031,3313,4692,90.976922,5.85641,5.819231,0.037179,29.4,0,617.480469,600,102.913411,156,2,4,17226,642,3.726924,8,70,274,484,67,12330,144,1.167883,31.3,8.7,5.6,3460.948718,92.25641,1151.179487,424.358974,2961.923077,3386.282051,493.25641,87.285694,493.294872,0,34538,0,0,78,5.135652],
    [1797290386411,16.4,16.007363,61.2,0,70.178,79,0,83,50.698675,15.049518,4.20759,12.480723,3.405783,3031,3313,4695,95.214665,2.901205,2.636145,0.26506,29.5,0,617.480469,600,102.913411,166,0,0,18165,429,2.361685,264,72,292,520,67,12341,145,1.174945,33.3,8.8,5.5,3480.614458,90.024096,1152.86747,422.626506,2974.686747,3397.313253,489.060241,87.416026,489.240964,0,29385,0,0,83,5.185114],
    [1797290391574,15.8,15.302002,63.4,0,75.373,82.218,0,79,54.052152,15.895823,4.232405,13.113291,0.77443,3031,3313,4680,91.366509,5.594937,5.496203,0.098734,29.4,0,617.492188,600,102.915365,158,1,0,18803,489,2.600649,8,72,277,505,67,12330,145,1.175994,32.7,8.8,6.3,3446.417722,96.417722,1145.367089,402.759494,2963.278481,3366.037975,496.683544,87.141617,496.670886,0,32361,0,0,79,5.162723],
    [1797290396695,15.9,16.404779,62.8,1.190476,69.797,87.587,1,84,47.08381,13.779286,4.075,12.000714,6.370595,3031,3313,4693,97.60694,1.545238,1.465476,0.079762,29.5,0,617.457031,600,102.909505,168,2,1,16313,258,1.581561,1893,74,281,480,67,12342,148,1.199157,30.9,9,5.7,3463.357143,102.059524,1149.964286,406.261905,2970.27381,3376.535714,499,87.124361,499.083333,0,29595,0,0,84,5.120459],
    [1797290401875,16.6,16.214035,60.3,0,69.084,80.622,0,84,49.79,14.584881,4.046667,12.395,3.24619,3031,3313,4692,96.606537,2.082143,2.021429,0.060714,29.2,0,617.457031,600,102.909505,168,0,0,17371,733,4.219676,264,75,294,510,67,12330,148,1.200324,31.9,9,5.7,3469.380952,95.011905,1150.988095,401.25,2972.440476,3373.690476,499,87.114901,499,0,29717,0,0,84,5.180697],
    [1797290407035,16.7,16.468582,59.8,1.176471,67.805,73.42,1,85,47.918,13.982,4.088,11.936,4.808,3031,3313,4692,97.983597,1.22,1.2,0.02,28.6,0,617.460938,600,102.910156,170,0,1,19217,1021,5.313004,8,73,295,492,67,12229,146,1.193883,31.5,8.8,5.5,3459.2,94,1150.658824,385.976471,2961.988235,3347.964706,499,87.028735,499,0,30128,0,0,85,5.161343],
    [1797290412158,16.7,16.397017,59.9,4.761905,69.961,83.707,4,84,47.497857,13.851905,4.042619,12.003095,7.170952,3031,3313,4700,98.004496,1.342857,1.263095,0.079762,29.7,0,617.421875,600,102.903646,168,7,0,19037,388,2.038136,8,73,306,489,67,12351,148,1.198284,31.2,9,5.3,3512.690476,96.821429,1156.261905,364.214286,2996.22619,3360.440476,503.583333,86.967385,503.535714,0,31312,0,0,84,5.122883],
    [1797290417268,14.8,16.246836,67.8,1.204819,71.223,84.853,1,83,47.399277,13.888072,3.814699,12.11253,7.79241,3031,3355,4708,96.606532,2.095181,2.018072,0.077108,29.4,0,617.503906,600,102.917318,166,1,1,19237,659,3.42569,4808,70,278,484,67,12330,144,1.167883,31.8,8.8,5.7,3478.216867,96.156627,1152.084337,360.891566,2976.445783,3337.337349,500.373494,86.961668,500.421687,0,31102,0,0,83,5.108687],
    [1797290422383,16.6,16.613146,60.2,4.705882,69.267,79.569,4,85,47.114,13.994,4.016,12.174,5.664,3031,3328,4700,98.393499,0.96,0.9,0.06,29.7,0,617.503906,600,102.917318,170,2,0,18853,820,4.34944,2685,69,307,501,67,12351,145,1.173994,32.1,8.8,5.3,3466.6,95.4,1150.964706,360.894118,2963.423529,3324.317647,497.658824,86.979019,497.8,0,32571,0,0,85,5.11643],
    [1797290427486,15.5,15.874587,64.6,3.703704,73.149,87.864,3,81,50.897407,14.865556,4.171358,12.59321,3.338148,3031,3330,4697,94.584157,3.52963,3.390123,0.139506,29.6,0,617.421875,600,102.903646,162,1,1,17705,471,2.660265,2499,70,273,478,67,12353,146,1.181899,30.9,8.8,5.8,3461.419753,95.790123,1152.802469,361.432099,2968.197531,3329.62963,494.246914,87.074716,494.111111,0,30157,0,0,81,5.102495],
    [1797290432602,16.8,16.618372,59.4,2.352941,69.316,80.3,2,85,46.834,13.788,3.866,12.048,7.322,3031,3314,4696,98.597716,0.8,0.76,0.04,29.6,0,617.417969,600,102.902995,170,1,0,17630,696,3.947816,264,69,294,478,67,12330,145,1.175994,30.6,8.8,5.4,3468.4,98.4,1151.482353,359.952941,2969.694118,3329.647059,499,86.966675,499,0,33378,0,0,85,5.114821],
    [1797290437735,15.6,15.386935,64.1,0,73.628,97.473,0,79,53.919241,15.812025,4.372152,13.15443,1.052658,3031,3313,4688,92.615184,4.874684,4.81519,0.059494,29.4,0,617.417969,600,102.902995,158,2,3,19435,614,3.159249,8,69,281,501,67,12330,146,1.184104,32.3,8.8,6.1,3466.379747,98.379747,1150.924051,362.924051,2969.126582,3332.050633,499,86.974852,499,0,29766,0,0,79,5.134226],
    [1797290442824,15.7,16.11215,63.8,1.219512,71.235,78.722,1,82,49.835854,14.717805,4.173415,12.155732,4.265,3031,3313,4700,96.806837,1.992683,1.952439,0.040244,29.4,0,617.417969,600,102.902995,164,0,0,18912,596,3.151438,8,94,279,484,67,12330,146,1.184104,31.7,8.8,5.7,3469.54878,98.987805,1152.987805,369.47561,2971.414634,3340.890244,499,87.004837,499,0,31442,0,0,82,5.089327],
    [1797290447985,16.4,15.887741,61.1,0,71.646,88.926,0,82,51.234512,15.032561,4.514024,12.616341,2.674634,3031,3313,4688,94.796997,3.214634,3.115854,0.09878,29.2,0,617.410156,600,102.901693,164,3,1,18841,453,2.404331,5302,96,294,507,67,12319,145,1.177044,32.5,8.8,5.8,3478.280488,97.378049,1157.707317,365.609756,2975.170732,3340.780488,496.439024,87.062533,496.390244,0,28463,0,0,82,5.161212],
    [1797290453133,15.6,16.1239,64.1,1.204819,71.06,82.512,1,83,49.14241,14.372169,4.157229,12.244337,4.527831,3031,3321,4716,96.162105,2.280723,2.240964,0.039759,30.3,0,617.421875,600,102.903646,166,0,3,17172,391,2.276962,264,85,283,480,67,12450,146,1.172691,31,8.9,5.7,3465.373494,90.409639,1153.289157,402.084337,2969.445783,3371.53012,485,87.423928,485,0,33121,0,0,83,5.147638],
    [1797290458261,16.5,16.378499,60.6,2.380952,71.275,81.502,2,84,47.743452,14.233571,4.182857,12.07369,5.815714,3031,3313,4705,97.806528,1.435714,1.37619,0.059524,29.5,0,617.425781,600,102.904297,168,1,2,16674,123,0.737675,8,84,303,504,67,12330,145,1.175994,32.2,8.8,5.5,3491.035714,93.035714,1155.821429,409.72619,2979.797619,3389.52381,497.940476,87.191124,497.952381,0,32409,0,0,84,5.128675],
    [1797290463444,15.9,15.436053,62.7,0,74.388,88.418,0,80,52.396,15.371,4.283875,12.522,3.18175,3031,3313,4700,92.198414,4.98375,4.83875,0.145,29.7,0,617.378906,600,102.896484,160,2,0,19210,322,1.67621,264,84,286,506,67,12362,146,1.181039,32.4,8.8,5.8,3480.2625,99.1375,1156.0375,397.7875,2969.95,3367.7375,494.25,87.202185,494.2,0,31385,0,0,80,5.182672],
    [1797290468571,16.8,16.385036,59.6,1.190476,70.433,88.485,1,84,47.940238,13.895952,4.06619,12.011905,5.475476,3031,3314,4700,97.366968,1.715476,1.620238,0.095238,29.5,0,617.386719,600,102.897786,168,0,1,16856,641,3.8028,264,74,296,487,67,12330,146,1.184104,31,8.8,5.4,3475.154762,95.97619,1149.77381,387.071429,2972.488095,3359.559524,498.940476,87.069056,499,0,31872,0,0,84,5.126629],
    [1797290473719,15.3,16.317764,65.5,2.380952,70.637,80.951,2,84,46.475714,13.976905,4.052857,12.122381,8.433571,3031,3335,4694,97.173473,1.758333,1.658333,0.1,29.5,0,617.394531,600,102.899089,168,1,3,18749,728,3.882874,5717,73,302,523,67,12342,145,1.17485,33.8,8.8,5.9,3478.380952,99.190476,1150.571429,364.97619,2975.535714,3340.511905,499,87.003556,499.083333,0,30812,0,0,84,5.147764],
    [1797290478856,16.5,16.351399,60.5,1.190476,69.203,86.551,1,84,48.742738,14.14869,3.934643,12.409524,5.688571,3031,3329,4701,97.009391,1.690476,1.632143,0.058333,29.5,0,617.386719,600,102.897786,168,2,0,18688,681,3.64405,776,70,304,504,67,12330,144,1.167883,32.6,8.7,5.6,3466.178571,92.738095,1145.916667,351.059524,2968.345238,3319.404762,490.309524,87.130018,490.214286,0,33568,0,0,84,5.137175],
    [1797290484001,16.7,16.516259,59.8,2.352941,70.397,79.002,2,85,46.92,13.74,4.052,12.022,7.082,3031,3314,4695,98.195628,1.04,1,0.04,29.4,0,617.390625,600,102.898438,170,0,1,16803,362,2.154377,6571,71,308,507,67,12320,144,1.168831,32.5,8.7,5.6,3485.2,93.2,1150.082353,356.388235,2975.376471,3331.764706,492.164706,87.129346,492.4,0,29839,0,0,85,5.146444],
    [1797290489149,13.9,15.347769,72.1,0,75.179,85.177,0,79,53.64,16.099114,4.263671,12.971519,2.479114,3031,3338,4685,92.198096,5.172152,4.935443,0.236709,29.4,0,617.292969,600,102.882161,158,4,0,16666,475,2.850114,5965,71,276,504,67,12330,144,1.167883,33.4,8.8,6,3475.379747,98.405063,1151.620253,355.911392,2973.936709,3329.848101,496.949367,87.013962,496.810127,0,29670,0,0,79,5.147328],
    [1797290494311,16.5,16.468719,60.5,0,69.731,78.299,0,85,48.126,14.282,3.938,11.974,5.928,3031,3291,4689,97.581868,1.46,1.4,0.06,30.3,0,617.289063,600,102.88151,170,1,0,18326,588,3.208556,8,69,284,488,67,12432,146,1.174389,31.2,8.8,5.8,3469,94.4,1148.823529,349.952941,2973.082353,3323.035294,495.058824,87.033876,495,0,29809,0,0,85,5.1613],
    [1797290499478,16.4,16.254568,61.1,2.380952,69.315,84.727,2,84,49.907857,14.424405,4.21869,12.427857,4.354643,3031,3314,4700,97.201525,1.808333,1.74881,0.059524,29.4,0,617.28125,600,102.880208,168,2,0,16595,218,1.313649,6385,70,272,486,67,12320,147,1.193182,31.3,8.9,6.1,3473.892857,102.642857,1149.571429,349.904762,2972.535714,3322.440476,499,86.942097,499,0,32947,0,0,84,5.167778],
    [1797290504647,16.5,16.24548,60.6,0,69.206,78.977,0,84,49.38881,14.47619,4.070833,12.23369,5.866429,3031,3326,4702,97.200261,1.713095,1.653571,0.059524,29.5,0,617.28125,600,102.880208,168,0,0,18242,300,1.644557,8,69,310,519,67,12330,145,1.175994,33.3,8.8,5.7,3492.857143,93.22619,1153.27381,352.27381,2980.940476,3333.214286,497.27381,87.018004,497.297619,0,32024,0,0,84,5.170669],
    [1797290509757,16.6,16.441625,60.2,2.380952,70.565,77.861,2,84,46.648095,13.754405,4.092024,11.7,8.478095,3031,3328,4714,98.003964,1.163095,1.083333,0.079762,29.4,0,617.28125,600,102.880208,168,1,1,19652,831,4.228577,6302,70,290,478,67,12309,146,1.186124,30.7,8.8,5.4,3495.714286,92.02381,1150.119048,354.880952,2984.380952,3339.261905,482.97619,87.364047,482.857143,0,31265,0,0,84,5.108984],
    [1797290514952,16.1,15.975302,61.9,2.409639,72.007,81.35,2,83,49.487229,14.343855,4.111566,12.224217,5.891928,3031,3314,4726,96.195625,2.439759,2.340964,0.098795,29.7,0,617.28125,600,102.880208,166,0,0,18997,379,1.995052,5337,69,297,495,68,12356,146,1.181612,31.7,8.8,5.6,3511.26506,96.216867,1152.036145,354.349398,2991.433735,3345.783133,505.26506,86.879804,505.144578,0,31225,0,0,83,5.19552],
    [1797290520087,13.8,15.968561,72.3,2.439024,71.923,102.139,2,82,48.651098,14.316463,4.086585,12.066463,7.608171,3031,3314,4698,95.439888,2.768293,2.709756,0.058537,29.2,0,617.5,600,102.916667,164,0,2,18334,1076,5.868877,844,70,289,517,67,12317,146,1.185354,34.5,8.8,6.2,3490.890244,94.47561,1148.353659,347.634146,2984.52439,3332.158537,492.914634,87.113589,492.902439,0,28570,0,0,82,5.13509],
    [1797290525277,16.5,14.837084,60.6,0,76.766,94.749,0,77,55.324545,16.302208,4.580649,13.08013,1.213377,3031,3316,4716,89.582345,7.025974,6.779221,0.246753,29.4,0,617.507813,600,102.917969,154,1,3,18999,514,2.705406,8,70,307,521,67,12330,146,1.184104,33,8.8,5.5,3507.935065,96.233766,1153.532468,352.363636,2992.298701,3344.662338,499,87.01759,499,0,32838,0,0,77,5.189699],
    [1797290530441,16.4,16.457247,61.2,3.529412,68.735,83.282,3,85,46.128,13.554,3.976,11.846,8.574,3031,3313,4708,98.393423,0.96,0.84,0.12,29.4,0,617.363281,600,102.89388,170,4,0,19783,769,3.887176,4141,76,290,510,67,12330,148,1.200324,32.2,8.9,5.4,3532,96,1151.929412,355.141176,3001.964706,3357.105882,502.494118,86.980669,502.4,0,29907,0,0,85,5.164898],
    [1797290535578,16.3,16.54499,61.4,4.705882,68.504,80.671,4,85,46.618,13.67,3.894,11.984,7.962,3031,3313,4691,98.196034,1.18,1.14,0.04,30.8,0,617.367188,600,102.894531,170,6,7,17415,650,3.732415,8,71,317,506,67,12468,145,1.162977,32.5,8.8,5.7,3498.2,88.2,1148.941176,352.458824,2989.258824,3341.717647,487.541176,87.268001,487.6,0,31810,0,0,85,5.137507],
    [1797290540698,16.9,16.605029,59.1,2.352941,69.063,81.585,2,85,47.56,13.844,4.018,11.692,5.28,3031,3313,4696,98.190502,1,0.98,0.02,28.7,0,617.292969,600,102.882161,170,1,3,19447,296,1.522086,7050,71,310,494,67,12316,145,1.17733,31.5,8.8,5.3,3469.6,95.2,1149.835294,348.270588,2969.858824,3318.129412,492.470588,87.076298,492.4,0,31475,0,0,85,5.118931],
    [1797290545768,16.9,16.76651,59,9.411765,70.641,84.25,8,85,43.922,12.83,3.816,11.38,10.286,3031,3313,4696,98.993059,0.72,0.64,0.08,29.6,0,617.308594,600,102.884766,170,0,4,17647,685,3.88168,4411,71,293,490,67,12330,145,1.175994,30.7,8.8,5.3,3484.8,93,1149.152941,388.082353,2973.105882,3361.188235,493.235294,87.203397,493.2,0,28739,0,0,85,5.06963]
]);
const sensors17=readColumns(
  't util gpuUsed gpuTotal clock temp power', [
    [1797290139599,29,3339,4096,1920,63,33.26],
    [1797290145580,77,3345,4096,1920,66,42.76],
    [1797290149605,54,3282,4096,1920,65,37.77],
    [1797290155678,99,3281,4096,1920,69,46.02],
    [1797290161692,66,3280,4096,1912,68,39.02],
    [1797290167757,22,3286,4096,1912,68,35.65],
    [1797290171758,61,3288,4096,1912,69,48.49],
    [1797290177793,54,3351,4096,1912,69,42.59],
    [1797290181817,99,3351,4096,1912,71,45.68],
    [1797290187825,99,3344,4096,1912,72,49.19],
    [1797290191887,95,3357,4096,1912,72,46.87],
    [1797290197884,47,3358,4096,1912,68,42.95],
    [1797290203975,92,3365,4096,1912,70,45.24],
    [1797290209929,99,3365,4096,1912,71,44.69],
    [1797290213931,99,3365,4096,1912,71,48.82],
    [1797290219973,81,3366,4096,1912,71,38.93],
    [1797290223984,14,3371,4096,1912,68,41.22],
    [1797290230013,69,3372,4096,1912,71,44.28],
    [1797290235999,69,3370,4096,1912,71,42.07],
    [1797290240024,94,3381,4096,1912,70,45.66],
    [1797290246078,99,3371,4096,1912,72,46.29],
    [1797290252029,95,3370,4096,1912,73,48.49],
    [1797290256042,30,3368,4096,1912,70,30.25],
    [1797290262084,72,3398,4096,1912,70,34.95],
    [1797290268081,13,3405,4096,1515,65,21.45],
    [1797290272104,79,3405,4096,1920,69,41.8],
    [1797290278184,2,3401,4096,1912,67,23.31],
    [1797290282195,99,3420,4096,1912,72,47.7],
    [1797290288207,99,3410,4096,1912,72,47.94],
    [1797290294230,92,3390,4096,1912,72,46.36],
    [1797290298246,99,3373,4096,1912,73,48.38],
    [1797290304279,97,3368,4096,1912,72,50.67],
    [1797290308294,99,3366,4096,1912,74,48.35],
    [1797290314321,85,3411,4096,1912,74,47.13],
    [1797290318354,96,3411,4096,1912,74,47.97],
    [1797290324378,99,3420,4096,1912,74,45.17],
    [1797290330404,85,3354,4096,1912,74,45.62],
    [1797290334426,99,3354,4096,1897,74,47.23],
    [1797290340483,99,3342,4096,1897,74,47.43],
    [1797290344488,99,3317,4096,1897,75,47.76],
    [1797290350507,99,3295,4096,1897,75,48.79],
    [1797290354515,76,3354,4096,1897,74,47.2],
    [1797290360578,99,3351,4096,1897,75,47.38],
    [1797290366588,77,3354,4096,1897,74,46.42],
    [1797290370630,94,3350,4096,1897,75,43.25],
    [1797290376673,90,3355,4096,1897,74,42.43],
    [1797290380652,99,3350,4096,1897,75,48.08],
    [1797290386698,85,3347,4096,1897,75,48.44],
    [1797290390689,92,3334,4096,1897,75,46.46],
    [1797290396721,99,3296,4096,1897,75,48.64],
    [1797290402711,99,3296,4096,1897,75,49.14],
    [1797290406746,94,3296,4096,1897,76,48.96],
    [1797290412774,99,3296,4096,1897,76,49.15],
    [1797290416789,92,3355,4096,1897,76,47.93],
    [1797290422841,99,3352,4096,1897,76,48.97],
    [1797290426885,99,3346,4096,1897,76,49.03],
    [1797290432869,97,3353,4096,1897,76,49.17],
    [1797290436901,99,3356,4096,1897,76,47.73],
    [1797290442957,88,3343,4096,1897,75,47.2],
    [1797290448967,95,3338,4096,1897,75,46.77],
    [1797290452987,86,3351,4096,1897,76,47.22],
    [1797290459013,99,3354,4096,1897,76,48.85],
    [1797290463008,99,3356,4096,1897,76,50.1],
    [1797290469021,99,3355,4096,1897,76,47.9],
    [1797290473058,99,3355,4096,1897,76,49.14],
    [1797290479071,99,3354,4096,1897,76,49.88],
    [1797290483089,99,3354,4096,1897,77,49.32],
    [1797290489109,84,3354,4096,1897,75,49.4],
    [1797290495134,99,3354,4096,1897,76,49.34],
    [1797290499146,99,3354,4096,1897,76,49.49],
    [1797290505155,99,3355,4096,1897,76,48.49],
    [1797290509159,88,3353,4096,1897,76,48.91],
    [1797290515207,99,3354,4096,1897,76,47.52],
    [1797290519201,99,3354,4096,1897,77,49.19],
    [1797290525231,99,3353,4096,1897,76,48.95],
    [1797290531276,99,3347,4096,1897,77,49.21],
    [1797290535258,99,3336,4096,1897,77,49.59],
    [1797290541287,96,3312,4096,1897,77,49.29],
    [1797290545297,99,3295,4096,1897,77,49.19]
]);
const sample = i => ({rows:demo[i],pulse:null});
let source=sample(0), name='Ejemplo · sin indicadores de cola', ref=demo[1], refName='Ejemplo · con indicadores',
    mode='example', cursor=null, target=20, feed=null, gpu=null, seen=0, liveHandle=null, generation=0;
const isReader=location.protocol==='file:' && /\/victory-monitor-[a-f\d]{32}\//i.test(location.pathname);
function text(id,v){$(id).textContent=v}
function message(s){text('message',s)}
function reset(label,kind,p=new VictoryParser()){
  generation++; liveHandle=null; gpu=null; seen=0; cursor=null; nvHistory=[];
  $('scene').value='';
  if(kind!=='example')$('preset').value='';
  source=p; name=label; mode=kind;
  if(ref===boat14||ref===boat13||ref===demo[1]||ref[0]===demo[0][0]){ref=[];refName=''}
  message('');render();
}
function status(){
  let recent=seen>0 && Date.now()-seen<8000;
  let age=(Date.now()-(source.pulse?.t??source.rows.at(-1)?.t??0))/1000;
  let active=recent && age>=-3 && age<14;
  text('state',mode==='example'?'Ejemplo guardado':mode==='file'?'Archivo':active?'En vivo':recent?'Registro sin novedades':'Sin señal');
  $('state').classList.toggle('active',active);
  text('when',time(source.pulse?.t??source.rows.at(-1)?.t));
  $('resume').hidden=!isReader||mode==='feed';
  if(gpu && Date.now()-gpu.t>8000){gpu=null;sensors()}
}
function sensors(gpu=deviceAt(cursor)){
  text('nvTime',gpu ? time(gpu.t) : '');
  let node=$('sensors'); node.replaceChildren();
  if(!gpu){node.textContent='Sin lectura de NVIDIA. El motor y la tarjeta se miden por separado.';return}
  const {util,gpuUsed,gpuTotal,clock,temp,power}=gpu;
  for(const [title,v,unit,max] of [
    ['Uso de GPU',util,'%',100],['VRAM del equipo',gpuUsed,' / '+f(gpuTotal,0)+' MiB',gpuTotal],
    ['Reloj',clock,' MHz'],['Temperatura',temp,' °C'],['Consumo',power,' W']]){
    let row=document.createElement('div');row.className='sensor';
    row.innerHTML='<div><span>'+title+'</span><b>'+f(v,unit===' W'?1:0)+(num(v)?unit:'')+'</b></div>';
    if(num(max)&&num(v)&&max>0){
      let m=document.createElement('meter');m.min=0;m.max=max;m.value=v;m.setAttribute('aria-label',title);row.append(m);
    }
    node.append(row);
  }
}
// Keep device readings separate from engine statistics. At a historical
// cursor, only pair samples within the two-second polling period plus jitter.
let nvHistory=[];
// Samples imported from older readers can contain an unsigned wrap in
// memory.used. Only physical totals are a hard bound. DXGI can go over budget.
function deviceMemory(h){
  return num(h?.gpuUsed)&&num(h.gpuTotal)&&h.gpuTotal>0&&h.gpuUsed>=0&&h.gpuUsed<=h.gpuTotal?h.gpuUsed:null;
}
function checkedDevice(h){
  return h&&deviceMemory(h)!==h.gpuUsed?{...h,gpuUsed:null}:h;
}
function deviceAt(t,exact=false){
  if(!exact&&cursor===null){
    if(mode!=='example')return checkedDevice(gpu);
    t=source.rows.at(-1)?.t;
  }
  if(!num(t))return null;
  let best=null;
  for(const s of nvHistory){
    if(Math.abs(s.t-t)<=2500 && (!best||Math.abs(s.t-t)<Math.abs(best.t-t)))best=s;
  }
  return checkedDevice(best);
}
function frameMs(r){
  if(num(r?.rate))return r.rate>0?1000/r.rate:null;
  return r?.ms??null;
}
function pct(v,b){return num(v)&&b>0?100*v/b:null}
function rail(amount,limit,color,mark){
  const w=Math.max(0,Math.min(100,pct(amount,limit)??0));
  return '<div class="rail"><i style="background:'+color+';width:'+w+'%"></i>'+
    (num(mark)?'<b style="left:'+pct(mark,limit)+'%"></b>':'')+'</div>';
}
function tile(title,v,unit,hint,amount,max,color){
  return '<div class="tile"><span>'+title+'</span><strong style="color:'+color+'">'+v+
      '<small>'+unit+'</small></strong>'+rail(amount,max,color)+'<small>'+hint+'</small></div>';
}
function memoryCard(r,h){
  const motor=num(r.own)&&r.budget>0;
  const card=!motor&&num(deviceMemory(h));
  const title=card?'VRAM total · NVIDIA':'VRAM del motor';
  const used=card?h.gpuUsed:r.own,limit=card?h.gpuTotal:r.budget;
  const ratio=pct(used,limit);
  const hint=motor&&used>limit?f(ratio)+' % · '+f(used-limit,0)+' MiB sobre el presupuesto':
    num(ratio)?f(ratio)+' % de '+f(limit,0)+' MiB':num(used)?'Presupuesto sin medir':'Sin lectura disponible';
  return {title,used,limit,ratio,hint};
}
function headline(row){
  let end=row??source.rows.at(-1)??{};
  let live=cursor===null&&source.pulse&&source.pulse.t>=(end.t??0)?source.pulse:end;
  let fps=live.rate??live.fps,ms=frameMs(live),ratio=pct(fps,target),mem=memoryCard(end,deviceAt(end.t,true));
  let budget=1000/target, delta=ms-budget, ok=num(ms)&&delta<=0;
  $('tiles').innerHTML=
    tile(cursor!==null?'Selección':source.pulse===live?'Pulso del motor':'Última lectura',f(fps,2),'FPS',
      num(ratio)?f(ratio,1)+' % de la meta · '+f(target,0)+' FPS':'Sin tasa disponible',fps,target,'var(--mint)')+
    tile('Tiempo por cuadro',f(ms),'ms',num(ms)?f(Math.abs(delta))+' ms '+(ok?'de margen':'sobre la meta'):'Meta de '+f(budget)+' ms',ms,budget,ok?'var(--mint)':'var(--gold)')+
    tile(mem.title,f(mem.used,0),num(mem.used)?'MiB':'',mem.hint,mem.used,mem.limit,mem.ratio>=95?'var(--rose)':'var(--blue)')+
    tile('Preparación',f(live.prep),'ms','Retorno a CPU '+f(live.back)+' ms',live.prep,budget,'var(--lilac)');
}
const baseTasks=[
  ['prep','Preparación','#baabff'],['copy','↳ Copias','#9588ed'],['tex','↳ Texturas','#9588ed'],
  ['back','Retorno a CPU','#77c4ff'],['wait','Pipelines','#ffc17b'],['gpuWait','Espera de GPU','#76e3bf']
];
function tasksFor(r){
  if(num(r.wait)||!num(r.fetchWait))return baseTasks;
  return baseTasks.map(t=>t[0]==='wait'?['fetchWait','↳ Espera de lectura',t[2]]:t);
}
function distribution(rows){
  const ms=rows.map(frameMs),sorted=ms.filter(num).sort((a,b)=>a-b);
  const q=p=>sorted[Math.ceil(sorted.length*p)-1]??null;
  const peak=q(1),worst=peak===null?-1:ms.indexOf(peak);
  const valid=rows.filter(r=>num(r.rate)&&num(r.n)&&r.dt>0);
  const sec=valid.reduce((s,r)=>s+r.dt,0),count=valid.reduce((s,r)=>s+r.n,0);
  const timed=rows.filter(r=>r.frameSamples>0&&num(r.within50));
  const samples=timed.reduce((s,r)=>s+r.frameSamples,0),within=timed.reduce((s,r)=>s+r.within50,0);
  return {ms,worst,peak,median:q(.5),p90:q(.9),sec,count,mean:sec?count/sec:null,
    samples,within,at50:pct(within,samples),
    met:valid.filter(r=>r.rate>=target).length,total:valid.length};
}
function heatColor(ms){
  return !num(ms)?'#415067':ms<=1000/target?'#67e6bf':ms<=1250/target?'#77c4ff':ms<=1500/target?'#ffc17b':'#ff8293';
}
// Each ratio uses the matching denominator from the same measurement.
// Labels and colors are constants. Values from the log are formatted as numbers.
function commandLanes(r){
  let lanes=[];
  function add(name,headline,note,v,limit,color){
    lanes.push({name,headline,note,value:pct(v,limit),color});
  }
  if(num(r.indirectRecorded))
    add('Indirectos grabados',f(r.indirectPct)+' %',f(r.indirectRecorded,0)+' por cuadro · '+f(r.indirectSkipped,0)+' omitidos',
      r.indirectPct,100,'#65e2bd');
  if(num(r.directCS)&&num(r.indirectCS))
    add('Cómputo por cuadro',f(r.directCS+r.indirectCS,0)+' llamadas',f(r.indirectCS,0)+' indirectas · '+f(r.directCS,0)+' directas',
      r.indirectCS,r.directCS+r.indirectCS,'#baabff');
  if(num(r.meshCalls)&&num(r.meshAppended)&&num(r.meshReduced))
    add('Mallas agrupadas',f(r.meshReduced,1)+' % menos llamadas',
        f(r.meshCalls,1)+' emitidas · '+f(r.meshAppended,1)+' agrupadas / cuadro',
        r.meshReduced,100,'#77dfca');
  if(num(r.hashJoined)&&num(r.hashPasses)&&r.hashJoined+r.hashPasses>0)
    add('Comprobación de búferes',f(r.hashJoined,1)+' envíos evitados',
        f(r.hashPasses,0)+' pasadas de hash por cuadro',
        r.hashJoined,r.hashPasses+r.hashJoined,'#b9aaff');
  if(num(r.clamps)&&r.clamps>0&&num(r.reusedClamp)&&r.reusedClamp>0&&r.reusedClamp<=r.clamps)
    add('Validación de indirectos',f(100*r.reusedClamp/r.clamps,1)+' % con espera previa',
        f(r.reusedClamp,1)+' de '+f(r.clamps,0)+' lotes por cuadro',
        r.reusedClamp,r.clamps,'#83bdff');
  if(num(r.timedTotal)&&num(r.timedIndirect))
    add('Perfil GPU · indirectos',f(r.timedIndirect)+' ms',f(r.timedTotal)+' ms en total · validación '+f(r.timedClamp)+' ms',
      r.timedIndirect,r.timedTotal,'#ffc17b');
  if(num(r.checked)&&num(r.fetched))
    add('Bloques recuperados',f(r.fetchedPct,2)+' %',f(r.fetched,0)+' de '+f(r.checked,0)+' · espera '+f(r.fetchWait)+' ms',
      r.fetched,r.checked,'#88b8ff');
  if(num(r.texMiB))
    add('Texturas del juego',f(r.texMiB,0)+(num(r.texLimit)?' / '+f(r.texLimit,0):'')+' MiB',
      f(r.texFull,0)+' pasadas sin espacio · '+f(r.texRemade,0)+' recreadas',
      r.texMiB,r.texLimit,r.texFull>0?'#ffc17b':'#65e2bd');
  if(num(r.texDue)&&num(r.texSlots))
    add('Cola de texturas',f(r.texDue,0)+' de '+f(r.texSlots,0),
      'Listos para revisar · '+f(r.texAge,0)+' cuadros máx.',
      r.texDue,r.texSlots,'#a7baff');
  if(num(r.dropProfile)&&num(r.dropCompiling)&&num(r.dropOther))
    add('Omisiones por perfil',num(r.profilePct)?f(r.profilePct,2)+' %':'Sin omisiones',
      f(r.dropCompiling,2)+' en compilación · '+f(r.dropOther,2)+' otras / cuadro',
      r.profilePct,100,r.dropOther>0?'#ffc17b':'#65e2bd');
  if(num(r.aliasCopies)&&num(r.aliasDirect))
    add('Copias entre formatos',num(r.aliasDirectPct)?f(r.aliasDirectPct)+' % directas':'Sin copias',
      f(r.aliasDirect,1)+' de '+f(r.aliasCopies,1)+' · '+f(r.aliasStaged,1)+' MiB intermedios',
      r.aliasDirect,r.aliasCopies,'#65e2bd');
  if(num(r.idle)&&num(r.prepIdle)&&num(r.titleIdle))
    add('Cola de VIctory vacía',f(r.idle)+' ms',f(r.prepIdle)+' en envío · '+f(r.titleIdle)+' esperando al juego',
      r.prepIdle,r.idle,'#baabff');
  return lanes;
}
function analysis(rows,refs,i){
  const r=rows[i]||{},d=distribution(rows),b=distribution(refs.filter(Boolean));
  const tasks=tasksFor(r);
  let budget=1000/target,limit=Math.max(budget,...tasks.map(([key])=>r[key]).filter(num))*1.04;
  text('costTime',time(r.t)+' · ms');
  $('costBars').innerHTML=tasks.map(([k,label,c])=>
    '<div class="task"><span>'+label+'</span>'+rail(r[k],limit,c,budget)+'<b>'+f(r[k])+'</b></div>').join('');
  text('reading','Marca vertical a '+f(budget)+' ms. Las tareas se solapan. Las filas con flecha están incluidas en la anterior sin flecha.');
  $('heat').innerHTML=d.ms.map((v,j)=>'<button data-index="'+j+'" aria-pressed="'+(i===j)+'" title="'+time(rows[j].t)+' · '+f(v)+' ms" aria-label="Intervalo '+(j+1)+'" style="background:'+heatColor(v)+'"></button>').join('');
  $('worst').disabled=d.worst<0;
  $('worst').onclick=()=>{if(d.worst>=0)choose(d.worst)};
  text('spanInfo','Media por cuadro · '+(rows.some(x=>!num(x.rate))?'incluye tasas anunciadas':'intervalos medidos'));
  $('bands').innerHTML=[1,1.25,1.5,2].map((m,j)=>
    '<span><i style="background:'+heatColor(budget*(m-.01))+'"></i>'+
      (j===3?'&gt; ':'≤ ')+f(budget*Math.min(1.5,m))+' ms</span>').join('');
  const previous=refs[i]??rows[i-1];
  let notes='';
  if(previous){
    const gap=key=>num(r[key])&&num(previous[key])?r[key]-previous[key]:null;
    const changes=tasks.filter(([k])=>num(gap(k))).sort(([a],[b])=>Math.abs(gap(b))-Math.abs(gap(a)));
    const [key,label]=changes[0]??[],delta=gap(key),rate=gap('rate');
    if(num(rate)&&num(delta))notes='Frente '+(refs[i]?'a la referencia':'al intervalo anterior')+
      ' a las '+time(previous.t)+'  ·  '+(rate>0?'+':'')+f(rate,2)+' FPS  ·  Mayor cambio de tiempo en '+
      label.replace('↳ ','').toLowerCase().replace('gpu','GPU').replace('cpu','CPU')+' ('+(delta>0?'+':'')+f(delta)+' ms).';
  }
  if(num(r.idle))notes+='  Cola sin trabajo de VIctory durante '+f(r.idle)+' ms por cuadro.';
  text('contrast',notes);
  let change=num(d.mean)&&b.mean>0&&d.total===b.total&&d.total===rows.length?100*(d.mean/b.mean-1):null;
  const stats=[
    ['Mediana',f(d.median)+' ms'],['P90 de intervalos',f(d.p90)+' ms'],
    ['Mayor demora · '+time(rows[d.worst]?.t),f(d.peak)+' ms'],
    ['Intervalos en meta',d.total?f(100*d.met/d.total,1)+' %':'—'],
    ['FPS medios vs. ref.',num(change)?(change>0?'+':'')+f(change,2)+' %':'—']
  ];
  $('stats').innerHTML=stats.map(([k,v])=>'<div><small>'+k+'</small><strong>'+v+'</strong></div>').join('');
  const lanes=commandLanes(r);
  $('commandStrip').hidden=!lanes.length;
  $('commandStrip').innerHTML=lanes.map(row=>'<div>'+row.name+'<b style="color:'+row.color+'">'+row.headline+'</b>'+
    rail(row.value,100,row.color)+'<small>'+row.note+'</small></div>').join('');
  $('spacing').hidden=!d.samples;
  $('spacing').innerHTML=d.samples?
    '<span>Cuadros en ≤50 ms · ventana <b>'+f(d.at50)+' %</b> ('+f(d.within,0)+' de '+f(d.samples,0)+')</span>'+
    rail(d.at50,100,'var(--mint)')+
    '<span>Selección · '+f(r.at50)+' % en ≤50 ms · P90 '+f(r.frameP90,2)+' ms · Máximo '+f(r.frameMax,2)+' ms</span>':'';
  text('average',d.sec?'Media de '+f(d.mean,2)+' FPS en '+f(d.sec)+' s · '+d.met+' de '+d.total+' intervalos en meta':'Faltan contadores para calcular la media ponderada');
}
function values(a,key){return a.map(r=>key==='rate'?r.rate??r.fps:r[key])}
function render(){
  status();
  text('series',name);
  let a=source.rows.slice(-60), n=a.length, b=ref.slice(-n);
  if(!n)b=[];
  while(b.length<n)b.unshift(null);
  let i=cursor===null?n-1:a.findIndex(r=>r.t===cursor);
  if(i<0&&n){cursor=null;i=n-1}
  headline(a[i]);sensors();analysis(a,b,i);
  $('cursor').disabled=n<2;$('cursor').max=Math.max(0,n-1);$('cursor').value=Math.max(i,0);
  const key=$('metric').value,fmt=fields.find(t=>t[0]===key)[2];
  let y1=values(a,key),y2=values(b.map(v=>v||{}),key);
  const aim=key==='rate'?target:['ms','frameP90','frameMax'].includes(key)?1000/target:null;
  const high=Math.max(1,...y1.filter(num),...y2.filter(num),aim??0);
  let top=Math.ceil(high*1.08*10)/10;
  const width=chartWidth(),end=width-17;
  $('trend').setAttribute('viewBox','0 0 '+width+' 222');
  const x=j=>n<=1?(58+end)/2:58+j*(end-58)/(n-1), y=v=>191-v*179/top;
  let svg='<defs><linearGradient id="shade" x2="0" y2="1"><stop stop-color="#65e2bd" stop-opacity=".23"/><stop offset="1" stop-color="#65e2bd" stop-opacity=".01"/></linearGradient></defs>';
  for(let j=1;j<n;j++)if(num(y1[j])&&num(y1[j-1]))
    svg+='<path d="M'+x(j-1)+' 191V'+y(y1[j-1])+'L'+x(j)+' '+y(y1[j])+'V191Z" fill="url(#shade)"/>';
  for(let j=0;j<=4;j++){
    let h=j*top/4,v=y(h);
    svg+='<path d="M58 '+v+'H'+end+'" stroke="#283647"/><text x="49" y="'+(v+4)+'" text-anchor="end">'+f(h,top>60?0:1)+'</text>';
  }
  if(aim!==null)svg+='<path d="M58 '+y(aim)+'H'+end+'" stroke="#f8be72" stroke-width="1.5" stroke-dasharray="6 5"/>';
  for(let [vals,color] of [[y2,'#88b8ff'],[y1,'#65e2bd']]){
    let d='',dots='';
    for(let j=0;j<n;j++)if(num(vals[j])){
      d+=(num(vals[j-1])?'L':'M')+x(j)+' '+y(vals[j]);
      dots+='<circle cx="'+x(j)+'" cy="'+y(vals[j])+'" r="'+(i===j?5:2.1)+'" fill="'+color+'"/>';
    }
    if(d)svg+='<path stroke-width="2.3" stroke-linejoin="round" stroke="'+color+'" fill="none" d="'+d+'"/>'+dots;
  }
  if(n){
    svg+='<path d="M'+x(i)+' 10V191" stroke="#c6d1df" stroke-dasharray="3 5"/>';
    for(let j of new Set([0,Math.floor(n/2),n-1]))if(j===0||n>2||j===n-1)
      svg+='<text x="'+Math.min(x(j),width-44)+'" y="215" text-anchor="middle">'+time(a[j].t)+'</text>';
  }
  $('trend').innerHTML=svg;
  text('currentKey',name);$('baseKey').hidden=!ref.length;text('baseKey',refName);
  $('goalKey').hidden=aim===null;text('goalKey','Meta de '+f(aim,1)+(key==='rate'?' FPS':' ms'));
  text('window',n?n+' muestras · '+time(a[0].t)+' – '+time(a[n-1].t):'Sin resúmenes completos');
  text('focus',n?time(a[i].t)+'   ·   '+f(y1[i],fmt)+(ref.length?'     /     '+f(y2[i],fmt):'')+(key==='rate'&&!num(a[i].rate)?'   (tasa anunciada)':''):'Esperando el primer resumen');
  $('details').innerHTML=fields.map(([k,label,d,good])=>{
    let v=a[i]?.[k],w=b[i]?.[k],change=num(v)&&num(w)?v-w:null;
    let cls=good&&change?(change*good>0?'ok':'warn'):'';
    const relative=good&&num(change)&&w>0?' ('+(change>0?'+':'')+f(100*change/w,1)+' %)':'';
    return '<tr><td>'+label+'</td><td>'+f(v,d)+'</td><td>'+f(w,d)+'</td><td class="'+cls+'">'+(num(change)&&change>0?'+':'')+f(change,d)+relative+'</td></tr>';
  }).join('');
}
function ingest(p,chunk,from,end,enc,reset){
  if(reset || end<p.offset || p.enc!==enc || p.offset<from){
    const lost=!reset && p.offset!==0 && p.offset<from;
    p.reader=new VictoryParser();p.decoder=new TextDecoder(enc);p.offset=from;p.enc=enc;p.dropFirst=from>0;
    if(lost)message('Faltan muestras. La lectura se reinició en el último bloque disponible.');
  }
  if(end>p.offset){
    let part=p.decoder.decode(chunk.subarray(p.offset-from),{stream:true});
    if(p.dropFirst){
      const split=part.indexOf('\n');
      if(split<0)part='';else{part=part.slice(split+1);p.dropFirst=false}
    }
    p.reader.push(part);p.offset=end;
  }
}
function reader(){return {offset:0,reader:new VictoryParser()}}
function detect(bytes){
  return bytes[0]===255&&bytes[1]===254?'utf-16le':bytes[0]===254&&bytes[1]===255?'utf-16be':'utf-8';
}
async function readFile(file,p,active){
  if(!p.enc||file.size<p.offset){
    let enc=detect(new Uint8Array(await file.slice(0,3).arrayBuffer()));
    ingest(p,new Uint8Array(),0,0,enc,true);
  }
  const start=Math.max(p.offset,file.size-32*1024*1024);
  let pos=p.enc==='utf-8'?start:start-(start%2);
  while(pos<file.size){
    if(!active())return;
    const next=Math.min(file.size,pos+524288);
    const bytes=new Uint8Array(await file.slice(pos,next).arrayBuffer());
    ingest(p,bytes,pos,next,p.enc,false);pos=next;
    await new Promise(done=>setTimeout(done,0));
  }
}
async function loadFile(evt,reference){
  const file=evt.target.files[0];evt.target.value='';if(!file)return;
  const p=reader(),g=generation;
  try{
    message('Leyendo '+file.name+'…');
    await readFile(file,p,()=>g===generation);
    if(g!==generation)return;
    p.reader.push(p.decoder?.decode()+'\n');
    if(!p.reader.rows.length&&!p.reader.pulse)throw new Error('No hay muestras de VIctory en el archivo.');
    if(reference){
      if(!p.reader.rows.length)throw new Error('Se necesita al menos un resumen completo para comparar.');
      ref=p.reader.rows;refName=file.name;render();
    }else reset(file.name,'file',p.reader);
    message(file.size>33554432?'Se leyeron los últimos 32 MiB del archivo.':'');
  }catch(e){message(e.message)}
}
async function openLive(){
  if(!window.showOpenFilePicker){message('Este navegador no ofrece seguimiento directo. Use el script local o abra una copia.');return}
  try{
    const [handle]=await window.showOpenFilePicker();
    reset(handle.name,'live');liveHandle=handle;
    const g=generation,p=reader();
    async function tick(){
      if(g!==generation)return;
      try{
        const file=await handle.getFile();
        await readFile(file,p,()=>generation===g);
        if(g!==generation)return;
        source=p.reader;seen=Date.now();message('');render();
      }catch(e){if(g===generation)message('No se pudo acceder a la muestra. Reintentando…')}
      if(g===generation)setTimeout(tick,2000);
    }
    tick();
  }catch(e){if(e.name!=='AbortError')message(e.message)}
}
function poll(){
  if(!isReader||mode!=='feed')return;
  const s=document.createElement('script');
  s.src='feed.js?t='+Date.now();
  s.onload=s.onerror=()=>{s.remove();if(mode==='feed')setTimeout(poll,2000)};
  document.head.append(s);
}
window.victoryFeed=packet=>{
  if(mode!=='feed'||!packet||!Number.isSafeInteger(packet.end)||packet.end<packet.from)return;
  if(feed.seq===packet.seq)return;
  const raw=atob(packet.b64);
  if(raw.length!==packet.end-packet.from)return;
  let bytes=new Uint8Array(raw.length);
  for(let i=0;i<raw.length;i++)bytes[i]=raw.charCodeAt(i);
  ingest(feed,bytes,packet.from,packet.end,packet.encoding||'utf-8',packet.reset);
  feed.seq=packet.seq;source=feed.reader;
  if(packet.reset)nvHistory=[];
  seen=packet.t;gpu=packet.nv?{...packet.nv,t:seen}:null;
  if(gpu){nvHistory.push(gpu);if(nvHistory.length>480)nvHistory.shift()}
  render();
};
function startFeed(){feed=reader();reset('Registro del motor','feed',feed.reader);poll()}
$('target').onchange=e=>{target=Math.max(1,Math.min(240,Math.round(+e.target.value||20)));e.target.value=target;render()};
$('open').onchange=e=>loadFile(e,false);
$('compare').onchange=e=>loadFile(e,true);
$('live').onclick=openLive;$('resume').onclick=startFeed;
$('clear').onclick=()=>{ref=[];refName='';render()};
$('pin').onclick=()=>{if(!source.rows.length)return;ref=source.rows.map(r=>({...r}));refName='Fijada a las '+time(ref.at(-1).t);render()};
$('metric').replaceChildren(...fields.map(([k,v])=>new Option(v,k)));
$('metric').onchange=render;$('latest').onclick=()=>{cursor=null;render()};
function choose(i){cursor=source.rows.slice(-60)[i]?.t??null;render()}
$('cursor').oninput=e=>choose(+e.target.value);
$('heat').onclick=e=>{if(e.target.dataset.index!==undefined)choose(+e.target.dataset.index)};
// Share the responsive coordinate system between the line and hit testing.
function chartWidth(){return Math.max(350,Math.min(1050,$('trend').clientWidth||1050))}
if(typeof ResizeObserver!=='undefined'){
  let lastWidth=chartWidth();
  new ResizeObserver(()=>{
    if(lastWidth!==chartWidth()){lastWidth=chartWidth();render()}
  }).observe($('trend'));
}
$('trend').onclick=e=>{
  let box=$('trend').getBoundingClientRect();
  const width=chartWidth(),w=Math.min(box.width,box.height*width/222);
  if(!w)return;
  const fraction=((e.clientX-box.left-(box.width-w)/2)*width/w-58)/(width-75);
  choose(Math.round(Math.max(0,Math.min(1,fraction))*Math.max(0,Math.min(source.rows.length,60)-1)));
};
$('export').onclick=()=>{
  if(!source.rows.length){message('No hay muestras para exportar.');return}
  let lines=[['utc',...fields.map(([k])=>k)].join(';')];
  for(let r of source.rows)lines.push([num(r.t)?new Date(r.t).toISOString():'',...fields.map(([k])=>num(r[k])?String(r[k]).replace('.',','):'')].join(';'));
  const url=URL.createObjectURL(new Blob([lines.join('\r\n')],{type:'text/csv;charset=utf-8'}));
  const link=document.createElement('a');link.href=url;link.download='victory-4gb.csv';link.click();setTimeout(()=>URL.revokeObjectURL(url),2000);
};
// Draw a shareable snapshot from one selected *report*. Never copy paths,
// filenames, raw log text, or a newer pulse into the export.
function snapshot(){
  const a=source.rows.slice(-60),n=a.length;
  if(!n){message('Espere al primer resumen completo para guardar una captura.');return}
  const i=cursor===null?n-1:a.findIndex(r=>r.t===cursor);
  if(i<0)return;
  const r=a[i],b=ref.slice(-n);
  while(b.length<n)b.unshift(null);
  const d=distribution(a),h=deviceAt(r.t,true),ms=frameMs(r);
  const tasks=tasksFor(r),mem=memoryCard(r,h);
  const canvas=document.createElement('canvas');
  const lanes=commandLanes(r);
  const columns=lanes.length>=7?4:lanes.length>4?3:lanes.length;
  canvas.width=1600;canvas.height=960+140*(columns?Math.ceil(lanes.length/columns):0);
  const ctx=canvas.getContext('2d'),mint='#65e2bd',sky='#88b8ff',gold='#ffc17b',white='#f2f7ff',dim='#aabccd';
  function box(x,y,w,height,c='#15212d'){
    ctx.fillStyle=c;ctx.fillRect(x,y,w,height);
  }
  function label(value,x,y,size=20,c=white,weight=500,width=1500){
    ctx.fillStyle=c;ctx.font=weight+' '+size+'px system-ui';ctx.fillText(value,x,y,width);
  }
  box(0,0,1600,canvas.height,'#0c121a');box(0,0,1600,6,mint);
  label('VIctory 4 GB',44,65,36,white,750);
  label('Dathi Monitor v19',314,65,25,mint,700);
  const names={dathi:'v17 vs. v14',crossing:'v17 · recorrido',latest:'v14 vs. v13',pair:'v8'};
  label(mode==='example'?'EJEMPLO · '+(names[$('preset').value]||'v9 A/B'):'REGISTRO · MOTOR',580,63,18,dim,700);
  label(new Date(r.t).toISOString()+'  /  '+time(r.t)+' local',1004,61,21,white,600,535);
  label($('scene').value.trim()||'Escena sin anotar',44,111,24,white,600,775);
  label('Muestra '+(i+1)+' de '+n+'    /    Meta '+f(target,0)+' FPS    /    '+f(1000/target)+' ms por cuadro',865,111,21,dim,500,675);
  const fps=r.rate??r.fps,extra=num(ms)?ms-1000/target:null;
  const cards=[
    [num(r.rate)?'FPS DEL INTERVALO':'FPS ANUNCIADOS',f(fps,2),f(pct(fps,target))+' % de la meta',mint],
    ['TIEMPO POR CUADRO',f(ms)+' ms',num(extra)?f(Math.abs(extra))+' ms '+(extra>0?'sobre la meta':'de margen'):'Sin medición',gold],
    [mem.title.toUpperCase(),num(mem.used)?f(mem.used,0)+' MiB':'—',mem.hint,mem.ratio>100?'#ff8293':sky],
    ['CAMBIO FRENTE A REF.',num(r.rate)&&b[i]?.rate>0?f(100*(r.rate/b[i].rate-1),2)+' %':'—',b[i]?'Referencia de '+f(b[i].rate,2)+' FPS':'Sin referencia','#baabff']
  ];
  cards.forEach(([k,v,note,color],j)=>{
    const x=44+j*381;box(x,142,367,147);box(x,142,367,4,color);
    label(k,x+20,180,17,dim,700);label(v,x+20,233,41,color,700);label(note,x+20,270,20,white,550,325);
  });
  box(44,309,932,338);box(994,309,558,338);
  label('FPS por intervalo',68,353,24,white,700);
  label('Actual',556,353,20,mint);if(ref.length)label('Referencia',654,353,20,sky);
  label('Meta',841,353,20,gold);
  const left=119,w=824,high=Math.max(target,...[...a,...b].map(v=>v?.rate??v?.fps).filter(num))*1.1;
  const x=j=>n===1?left+w/2:left+w*j/(n-1),y=v=>583-188*v/high;
  for(let j=0;j<=4;j++){
    const v=high*j/4;label(f(v),64,y(v)+6,17,dim,500,50);box(left,y(v),w,1,'#344355');
  }
  for(let j=0;j<w;j+=16)box(left+j,y(target),9,2,gold);
  for(const [series,color] of [[b,sky],[a,mint]]){
    ctx.strokeStyle=color;ctx.lineWidth=3;ctx.beginPath();
    let valid=false;
    series.forEach((p,j)=>{
      const v=p?.rate??p?.fps;
      if(num(v)){
        if(valid)ctx.lineTo(x(j),y(v));else ctx.moveTo(x(j),y(v));
        if(j===i)box(x(j)-5,y(v)-5,10,10,color);
      }
      valid=num(v);
    });
    ctx.stroke();
  }
  box(x(i),383,1,202,white);
  label(time(a[0].t),left,622,18,dim);label('Selección · '+time(r.t),430,622,18,mint);label(time(a.at(-1).t),859,622,18,dim);
  label('Tareas del motor  /  ms',1019,353,24,white,700);
  const limit=Math.max(1000/target,...tasks.map(([k])=>r[k]).filter(num));
  tasks.forEach(([k,title,c],j)=>{
    const py=394+37*j;
    label(title,1019,py,19);box(1200,py-12,255,9,'#334455');
    if(num(r[k]))box(1200,py-12,255*r[k]/limit,9,c);
    box(1200+255*1000/target/limit,py-17,1,19,white);label(f(r[k]),1470,py,19,white,650,74);
  });
  label('Las tareas se solapan. Evite sumar sus tiempos.',1019,624,17,dim);
  box(44,665,1508,142);
  label('Estabilidad',68,702,23,white,700);
  label('Media '+f(d.mean,2)+' FPS en '+f(d.sec)+' s     /     P90 de intervalos '+f(d.p90)+' ms     /     Máximo '+f(d.peak)+' ms     /     En meta '+d.met+' de '+d.total,285,702,19,white,500,1216);
  d.ms.forEach((m,j)=>box(68+1460*j/n,721,1460/n-3,23,heatColor(m)));
  box(68+1460*i/n,749,1460/n-3,3,white);
  label('Cola GPU '+f(r.busy)+' %     /     Dibujos '+f(r.draw,0)+'     /     Sin pipeline '+f(r.dropped,0)+'     /     Indirectos omitidos '+f(r.indirect,0)+'     /     Fallos de shader observados '+f(r.shaderFails,0),68,785,19,dim,500,1450);
  label(h?'NVIDIA   '+time(h.t)+'    /    GPU '+f(h.util,0)+' %    /    '+f(h.gpuUsed,0)+' de '+f(h.gpuTotal,0)+' MiB    /    '+f(h.clock,0)+' MHz    /    '+f(h.temp,0)+' °C    /    '+f(h.power)+' W':'NVIDIA   /   Sin lectura a ±2,5 s del resumen seleccionado',44,858,22,sky,600);
  label($('contrast').textContent,44,899,20,white,500,1460);
  const footer=d.samples?
    '≤50 ms en la ventana · '+f(d.within,0)+' de '+f(d.samples,0)+' ('+f(d.at50)+' %)   /   Selección · P90 '+f(r.frameP90,2)+' ms · Máximo '+f(r.frameMax,2)+' ms':
    'Intervalos de '+time(a[0].t)+' a '+time(a.at(-1).t)+'  ·  '+f(d.sec)+' s con contador  ·  Los guiones indican datos ausentes.';
  label(footer,44,936,18,dim,500,1220);
  lanes.forEach((row,j)=>{
    const width=1520/columns,x=44+width*(j%columns),y=140*Math.floor(j/columns);
    box(x,958+y,width-12,122);
    label(row.name,x+16,984+y,17,dim,500,width-44);
    label(row.headline,x+16,1018+y,25,row.color,700,width-44);
    box(x+16,1031+y,width-44,5,'#2e4256');
    box(x+16,1031+y,(width-44)*Math.min(100,row.value??0)/100,5,row.color);
    label(row.note,x+16,1062+y,16,white,500,width-44);
  });
  label('DATHI    /    19',1365,936,21,mint,760);
  return canvas;
}
$('shot').onclick=()=>{
  const canvas=snapshot();if(!canvas)return;
  canvas.toBlob(blob=>{
    if(!blob){message('No se pudo crear la imagen.');return}
    const url=URL.createObjectURL(blob),link=document.createElement('a');
    link.href=url;link.download='VIctory-Dathi-'+Date.now()+'.png';link.click();
    setTimeout(()=>URL.revokeObjectURL(url),5000);
  },'image/png');
};
$('preset').onchange=()=>{
  const kind=$('preset').value,pair=kind==='pair',route=kind==='route',boat=kind==='boat';
  if(!kind)return;
  if(kind==='dathi'||kind==='crossing'){
    const still=kind==='dathi';
    const rows=still?dathi17.slice(30):dathi17.slice(0,30);
    ref=[];refName='';
    reset(still?'v17 · Dathi':'v17 · recorrido','example',{rows,pulse:null});
    if(still){ref=boat14;refName='v14 · sin capturas'}
    nvHistory=sensors17.slice();
    $('scene').value=still?'Lancha · 720p medio · v17 vs. v14':'Recorrido · 720p medio · Dathi Build v17';
    render();
    return;
  }
  if(kind==='latest'){
    reset('v14 · sin capturas','example',{rows:boat14,pulse:null});
    ref=boat13;refName='v13 · perfilado';nvHistory=sensors14.slice();
    $('scene').value='Lancha · 720p medio · v14 vs. v13 perfilado';
    render();
    return;
  }
  const rows=pair?demo[0]:route?demo[2].slice(0,30):boat?demo[2].slice(30):demo[2];
  reset(pair?'Ejemplo v8 · sin indicadores de cola':'Ejemplo v9 · A/B', 'example',{rows,pulse:null});
  ref=pair?demo[1]:route?demo[0].slice(0,30):[];
  refName=pair?'v8 · con indicadores':route?'v8 · sin indicadores':'';
  $('scene').value=(route?'Recorrido':boat?'Bote quieto':'Recorrido y bote')+' · 720p medio';
  render();
};
if(isReader)startFeed();else{
  $('preset').value='dathi';$('preset').onchange();
}
setInterval(status,1000);
