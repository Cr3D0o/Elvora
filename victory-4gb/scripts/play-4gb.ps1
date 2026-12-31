<#
.SYNOPSIS
  Starts the title on a small card (measured on an RTX 3050 Laptop 4 GB, Series S profile).

.DESCRIPTION
  -Quality picks a preset; -TextureScale, -RenderScale and -TextureBudgetMB override it.

    low     everything that costs frame time lowered: textures at 0.25, render scale 0.5, the engine's
            own shadow, volumetric and tessellation settings low (-LowEngine), less drawn far away
            (-LessFar) and no light through the sea (-NoWaterLight). For the most frames on 4 GB.
    medium  textures at 0.25, render scale 0.5, the sea's light on. The default, and the set the
            measurements are made with (it was called "low" before 30 November).
    dathi   medium at 1280x720 with the 4 GB buffer and texture budgets, water and decal fixes,
            shared ambient gather, direct packed light copies and one-second monitor updates.
            Use -More VICTORY_OUTPUT=1920x1080 to request a different output size.
    high    for cards with more memory: textures at 1, the title's own render size, 2,500 MB of
            textures. On a 4 GB card it is a look, not a way to play.

  Texture scale is per side: 0.5 keeps a quarter of a texture's bytes, 0.25 a sixteenth
  (VICTORY_TEXTURE_DROP_MIPS 1 and 2). On a 4 GB card the layer lets title textures fill about
  840 MB and no more, so a smaller scale means more textures present, not only smaller ones.

  Render scale 0.5 uses the title's own upscaler. "native" leaves the Series S profile as it is
  (two thirds, FSR4). A full-size render does not exist on this profile: the title stops at its
  own render-target pool check.

  The sea's light (three compute programs that 32-lane cards refuse otherwise) is on by default:
  about 3 % of the frame on the RTX 3050 Laptop. -NoWaterLight leaves it out.

  -LowEngine lowers shadow, volumetric, tree tessellation, grass-shadow and tessellation work in the title's engine.
  -LessFar lowers the title's own level-of-detail distances: fewer draws a frame, less far away.

.EXAMPLE
  scripts\play-4gb.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe'
.EXAMPLE
  scripts\play-4gb.ps1 -Exe '...' -Quality low -TextureScale 0.5
.EXAMPLE
  scripts\play-4gb.ps1 -Exe '...' -Quality high -Show
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('low', 'medium', 'high', 'dathi')][string]$Quality = 'medium',
    [ValidateSet('1', '0.5', '0.25')][string]$TextureScale,
    [ValidateSet('0.5', 'native')][string]$RenderScale,
    [int]$TextureBudgetMB,
    # Leaves the water's transmission programs untranslated, as before (dark sea, about 3 % less frame).
    [switch]$NoWaterLight,
    # The title's own level-of-detail settings lowered (LOD scale 0.35 for Series S's 0.5, small objects
    # culled 2.5 times sooner, vehicles half a level down): fewer draws a frame, less far away.
    [switch]$LessFar,
    # The engine's shadow, volumetric, tree tessellation, grass-shadow and tessellation settings lowered.
    [switch]$LowEngine,
    # Keeps pipelines\early-pipelines.txt of the cache folder (removed before each start otherwise:
    # with it the second and later runs come out in bands of colour and without clouds).
    [switch]$KeepEarly,
    # The layer's executable; target\release\victory.exe of this checkout if not given, else
    # target\diag\victory.exe. The release build has no diagnostics counters in it and is the
    # faster of the two here.
    [string]$Victory,
    # More switches, or other values for the ones set here: 'VICTORY_X=1', 'VICTORY_Y=' (empty: not set); several in one string with ";" between.
    [string[]]$More,
    # Prints the switches and starts nothing.
    [switch]$Show
)
if (-not $Victory) {
    $Victory = Join-Path $PSScriptRoot '..\target\release\victory.exe'
    if (-not (Test-Path $Victory)) { $Victory = Join-Path $PSScriptRoot '..\target\diag\victory.exe' }
}

$presets = @{
    low    = @{ Texture = '0.25'; Render = '0.5';    Budget = 0 }
    medium = @{ Texture = '0.25'; Render = '0.5';    Budget = 0 }
    dathi  = @{ Texture = '0.25'; Render = '0.5';    Budget = 600 }
    high   = @{ Texture = '1';    Render = 'native'; Budget = 2500 }
}
$p = $presets[$Quality]
if ($Quality -eq 'low') { $LowEngine = $true; $LessFar = $true; $NoWaterLight = $true }
if ($TextureScale) { $p.Texture = $TextureScale }
if ($RenderScale) { $p.Render = $RenderScale }
if ($PSBoundParameters.ContainsKey('TextureBudgetMB')) { $p.Budget = $TextureBudgetMB }

$set = [ordered]@{
    VICTORY_LEVELS_ON_DEMAND  = '1'
    VICTORY_TEXTURE_NO_WAIT   = '1'
    VICTORY_AMBIENT           = '0.8'
    VICTORY_AMBIENT_AIR       = '1.5'
    VICTORY_AMBIENT_SETTLE    = '250,3'
    VICTORY_AMBIENT_MARCH     = '3'
    VICTORY_FILL_TITLE        = '1'
    VICTORY_RELAY_COPY        = '1'
    VICTORY_CARD_REHASH_RUNS  = '1'
    VICTORY_JOIN_COPIES       = '1'
    VICTORY_INDIRECT_WINDOW   = '1'
    VICTORY_INDIRECT_BATCH    = '2'
    VICTORY_NAN_SCRUB         = '1'
    # Renderer port 6 (measured +4.2 ms on the RTX 3050 4 GB): guards' lock shared.
    VICTORY_PORT_GUARD        = '1'
    # cool_fox bb070ded0: leave 1 GiB (not 3) of the 4 GB budget reserved for render targets,
    # so the texture queue stops evicting at 5 s. Off unless set; here it is set.
    VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1024'
    # The title ends itself when its main loop has not ticked for 30 s, as while its first frames
    # wait for their pipelines on a cold shader cache (a crash in the first cutscene); with bit 0 of
    # title+0x71b6330 kept set its watchdog starts over (build 1.0.2.1).
    VICTORY_POKE              = '71b6330:1'
    VICTORY_BAKE_SOURCES      = 'full'
    VICTORY_TEXTURE_DROP_MIPS = @{ '1' = '0'; '0.5' = '1'; '0.25' = '2' }[$p.Texture]
}
if ($p.Render -eq '0.5') {
    $set.VICTORY_UPSCALER = '6'
    $set.VICTORY_RENDER_SCALE = '0.5'
}
# The three water transmission programs (the light through the sea, and underwater) translate on
# 32-lane cards only with the wave-wide form tried last. Without them the sea is a dark grey-blue.
if (-not $NoWaterLight) { $set.VICTORY_WAVE_WIDE = 'last' }
if ($Quality -eq 'dathi') {
    $set.VICTORY_OUTPUT = '1280x720'
    $set.VICTORY_CARD_BUFFERS_MIN_MB = '1'
    $set.VICTORY_CARD_BUFFERS_MB = '640'
    $set.VICTORY_CARD_STEPS = '1'
    $set.VICTORY_TIMER_LOG = '1'
    $set.VICTORY_PULSE = '1'
    $set.VICTORY_GUARD_HOT = '200'
    $set.VICTORY_ASYNC_SUBMIT = '1'
    $set.VICTORY_GATHER_SHARED = '1'
    $set.VICTORY_LIST_SKIP_RAW = '1'
    $set.VICTORY_ALIAS_PACKED = '1'
    $set.VICTORY_TEXTURE_BUDGET_SWEEP = '1'
    $set.VICTORY_DEFRAG_SCAN = '1'
    if (-not $NoWaterLight) { $set.VICTORY_WATER_INIT = '1' }
}
if ($LessFar) {
    $set.VICTORY_LOD_SCALE = '0.35'
    $set.VICTORY_SMALL_CULL = '2.5'
    $set.VICTORY_VEHICLE_LOD_BIAS = '0.5'
}
if ($LowEngine) {
    $set.VICTORY_LOW_SHADOWS = '1'
    $set.VICTORY_LOW_VOLUMETRIC = '1'
    $set.VICTORY_TREE_TESS = '0'
    $set.VICTORY_GRASS_SHADOWS = '0'
    $set.VICTORY_SHADOW_EXTRAS = '0'
    $set.VICTORY_TESS_LOW = '1'
}
if ($p.Budget -gt 0) { $set.VICTORY_TEXTURE_BUDGET_MB = "$($p.Budget)" }
# rt_off_hashes.txt: the ray-tracing resolves (trustno1-coder's list). rt_work_off_hashes.txt: work done
# only for ray tracing, which does not run here: the 41 bvh_skinning programs (about 22 ms of card
# time a frame), the probes' CS_Primary_GatherCopy (about 50 ms) and three more passes of the light
# probes (GatherVBuffer, ShadeCopy, RegisterAllocationRequests: about 19 ms), whose light the ambient
# stand-in already replaces.
$skip = 'rt_off_hashes.txt', 'rt_work_off_hashes.txt' | ForEach-Object { Join-Path $PSScriptRoot $_ } |
    Where-Object { Test-Path $_ } | ForEach-Object { (Get-Content $_ -Raw) -replace '\s', '' }
# VICTORY_LEAVE_OUT, not VICTORY_SKIP_PIPELINES: the latter exists in diagnostics builds only.
if ($skip) { $set.VICTORY_LEAVE_OUT = $skip -join ',' }
# -More wins over everything above; an empty value takes the switch out.
foreach ($pair in ($More | ForEach-Object { "$_" -split ";" } | Where-Object { $_.Trim() })) {
    $name, $value = "$pair".Split('=', 2)
    $name = $name.Trim()
    if ($name -notmatch '^VICTORY_[A-Z0-9_]+$') { throw "-More expects VICTORY_NAME=value, not '$pair'" }
    if ($value) { $set[$name] = $value.Trim() } else { $set.Remove($name) }
}

"quality ${Quality}: textures at $($p.Texture), render scale $($p.Render)" + $(if ($p.Budget) { ", $($p.Budget) MB of textures" }) +
    $(if ($LowEngine) { ', engine settings low' }) + $(if ($LessFar) { ', less drawn far away' }) + $(if ($NoWaterLight) { ', no light through the sea' })
if ($Show) {
    $set.GetEnumerator() | ForEach-Object {
        $v = $_.Value; if ($v.Length -gt 60) { $v = $v.Substring(0, 40) + "... ($($v.Length) characters)" }
        "$($_.Key)=$v"
    }
    return
}
if (-not (Test-Path $Victory)) { throw "no ${Victory}: build it first (cargo build --release -p victory)" }
if (-not (Test-Path $Exe)) { throw "no $Exe" }
# The list of pipelines to start during loading is removed before each start. With it, runs on a
# warm cache came out in bands of colour, without clouds and with posterised skin on the RTX 3050
# Laptop (2 of 2 on this branch, 6 of 7 on the merged tree); without it 2 of 2 were clean. The
# pipelines still come from the host's library; the list is written again during play.
# shortcut: looks in VICTORY_CACHE_DIR or %LOCALAPPDATA%\victory\cache only, not a cache_dir set in the config file; drop this when the early start is fixed in the layer.
if (-not $KeepEarly) {
    $cache = if ($set.VICTORY_CACHE_DIR) { $set.VICTORY_CACHE_DIR } elseif ($env:VICTORY_CACHE_DIR) { $env:VICTORY_CACHE_DIR } else { Join-Path $env:LOCALAPPDATA 'victory\cache' }
    Remove-Item (Join-Path $cache 'pipelines\early-pipelines.txt') -ErrorAction SilentlyContinue
}
$set.GetEnumerator() | ForEach-Object { Set-Item "env:$($_.Key)" $_.Value }
& $Victory run $Exe --console series-s --execute
