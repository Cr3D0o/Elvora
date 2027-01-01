# Inspect the four launch profiles without starting a title or changing the caller's environment.
$ErrorActionPreference = 'Stop'
$play = Join-Path $PSScriptRoot 'play-4gb.ps1'
function Get-VictoryPreview([hashtable]$Options) {
    $flags = @{}
    foreach ($line in (& $play -Exe 'preview only' -Show @Options)) {
        if ($line -match '^(VICTORY_[A-Z0-9_]+)=(.*)$') {
            if ($flags.ContainsKey($Matches[1])) { throw "Duplicate switch $($Matches[1])" }
            $flags[$Matches[1]] = $Matches[2]
        }
    }
    return $flags
}
function Assert-VictoryFlags([hashtable]$Flags, [hashtable]$Expected) {
    foreach ($key in $Expected.Keys) {
        if ($Expected[$key] -cne $Flags[$key]) { throw "Unexpected $key in the launch preview" }
    }
}

$before = [Environment]::GetEnvironmentVariable('VICTORY_WATER_INIT')
$original = Get-VictoryPreview @{}
$medium = Get-VictoryPreview @{Quality = 'medium'}
Assert-VictoryFlags $original $medium
if ($original.Count -ne $medium.Count) { throw 'The default preset changed' }
$profile = Get-VictoryPreview @{Quality = 'dathi'}
Assert-VictoryFlags $profile $medium
Assert-VictoryFlags $profile @{
    VICTORY_TEXTURE_BUDGET_MB = '600'
    VICTORY_TEXTURE_DROP_MIPS = '2'
    VICTORY_RENDER_SCALE = '0.5'
    VICTORY_OUTPUT = '1280x720'
    VICTORY_CARD_BUFFERS_MB = '640'
    VICTORY_CARD_BUFFERS_MIN_MB = '1'
    VICTORY_INDIRECT_BATCH = '2'
    VICTORY_WAVE_WIDE = 'last'
    VICTORY_WATER_INIT = '1'
    VICTORY_DEFRAG_SCAN = '1'
    VICTORY_ALIAS_PACKED = '1'
    VICTORY_GATHER_SHARED = '1'
    VICTORY_LIST_SKIP_RAW = '1'
    VICTORY_TEXTURE_BUDGET_SWEEP = '1'
    VICTORY_PULSE = '1'
    VICTORY_LOW_SHADOWS = $null
    VICTORY_SMALL_CULL = $null
}
foreach ($quality in 'low', 'medium', 'high') {
    $other = Get-VictoryPreview @{Quality = $quality}
    Assert-VictoryFlags $other @{VICTORY_WATER_INIT = $null; VICTORY_DEFRAG_SCAN = $null; VICTORY_LIST_SKIP_RAW = $null}
}
$custom = Get-VictoryPreview @{
    Quality = 'dathi'
    NoWaterLight = $true
    TextureBudgetMB = 0
    RenderScale = 'native'
    TextureScale = '0.5'
    More = 'VICTORY_GATHER_SHARED=0;VICTORY_OUTPUT=1920x1080;VICTORY_LIST_SKIP_RAW='
}
Assert-VictoryFlags $custom @{
    VICTORY_WAVE_WIDE = $null
    VICTORY_WATER_INIT = $null
    VICTORY_TEXTURE_BUDGET_MB = $null
    VICTORY_RENDER_SCALE = $null
    VICTORY_TEXTURE_DROP_MIPS = '1'
    VICTORY_GATHER_SHARED = '0'
    VICTORY_OUTPUT = '1920x1080'
    VICTORY_LIST_SKIP_RAW = $null
}
if ([Environment]::GetEnvironmentVariable('VICTORY_WATER_INIT') -cne $before) { throw 'Preview modified the environment' }
'Launch previews passed for all four profiles and manual overrides.'
