<#
.SYNOPSIS
  Named copies of the game's saves, to start a run at a chosen point of the game.

.DESCRIPTION
  The layer keeps the title's saves in %LOCALAPPDATA%\victory\data\<title id>\saves (a few
  hundred KB). A "scene" is a copy of those folders under ...\victory\scenes\<name>.

    -List          the scenes kept
    -Keep <name>   copies the saves as they are now into scene <name> (play to the point first,
                   let the game save, close it, then keep)
    -Use <name>    puts scene <name> back as the saves; what was there goes to scene
                   "before-<name>" first, so nothing is lost
    -Fresh         a new game: the saves go to scene "before-fresh" and the save slots (the
                   SARC* containers) are removed, so the title starts from its beginning. The
                   player's profile and settings containers stay: the profile holds what the
                   player has already agreed to on the title's first screens, and without it the
                   title stops there again
    -Export <name> -To <zip>   a scene as a ZIP, to pass to someone with the same game version
    -Import <zip>  -As <name>  a scene from such a ZIP

  The game must not be running. Saves are your own play data: they hold no game files, but
  they are not for this repository either.
#>
param(
    [switch]$List,
    [string]$Keep,
    [string]$Use,
    [switch]$Fresh,
    [string]$Export,
    [string]$To,
    [string]$Import,
    [string]$As,
    # Where the layer keeps its data; %LOCALAPPDATA%\victory unless VICTORY_HOME says otherwise.
    [string]$VictoryHome
)
$ErrorActionPreference = 'Stop'
if (-not $VictoryHome) { $VictoryHome = if ($env:VICTORY_HOME) { $env:VICTORY_HOME } else { Join-Path $env:LOCALAPPDATA 'victory' } }
$data = Join-Path $VictoryHome 'data'
$scenes = Join-Path $VictoryHome 'scenes'

function Assert-Name($name) {
    if ($name -notmatch '^[A-Za-z0-9][A-Za-z0-9 _.-]{0,60}$') { throw "a scene name is letters, digits, spaces, '_', '.' and '-': not '$name'" }
}
function Assert-Stopped {
    if (Get-Process victory -ErrorAction SilentlyContinue) { throw 'the game is running: close it first (its saves would be copied half written)' }
}
# Every title's saves folder under the data folder, as (title id, path).
function Get-Saves {
    if (-not (Test-Path $data)) { return @() }
    Get-ChildItem $data -Directory | ForEach-Object {
        $s = Join-Path $_.FullName 'saves'
        if (Test-Path $s) { [pscustomobject]@{ Title = $_.Name; Path = $s } }
    }
}
function Copy-ToScene($name) {
    $saves = @(Get-Saves)
    if (-not $saves) { throw "no saves under ${data}: play until the game saves once" }
    $dest = Join-Path $scenes $name
    if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
    foreach ($s in $saves) {
        $d = Join-Path $dest $s.Title
        New-Item $d -ItemType Directory -Force | Out-Null
        Copy-Item $s.Path $d -Recurse
    }
}

if ($Keep) {
    Assert-Name $Keep; Assert-Stopped
    Copy-ToScene $Keep
    "kept the saves as scene '$Keep'"
}
elseif ($Use) {
    Assert-Name $Use; Assert-Stopped
    $from = Join-Path $scenes $Use
    if (-not (Test-Path $from)) { throw "no scene '$Use' (see -List)" }
    if (@(Get-Saves)) { Copy-ToScene "before-$Use" }
    foreach ($title in Get-ChildItem $from -Directory) {
        $target = Join-Path (Join-Path $data $title.Name) 'saves'
        if (Test-Path $target) { Remove-Item $target -Recurse -Force }
        New-Item (Split-Path $target) -ItemType Directory -Force | Out-Null
        Copy-Item (Join-Path $title.FullName 'saves') $target -Recurse
    }
    "the saves are now scene '$Use' (what was there: scene 'before-$Use')"
}
elseif ($Fresh) {
    Assert-Stopped
    if (@(Get-Saves)) { Copy-ToScene 'before-fresh' }
    # A container is a folder two levels under a user's folder; only the save slots go.
    foreach ($s in Get-Saves) {
        Get-ChildItem $s.Path -Directory | ForEach-Object { Get-ChildItem $_.FullName -Directory } |
            ForEach-Object { Get-ChildItem $_.FullName -Directory } |
            Where-Object { $_.Name -like 'SARC*' } | Remove-Item -Recurse -Force
    }
    "a new game: the save slots are gone (what was there: scene 'before-fresh'); profile and settings kept"
}
elseif ($Export) {
    Assert-Name $Export
    $from = Join-Path $scenes $Export
    if (-not (Test-Path $from)) { throw "no scene '$Export' (see -List)" }
    if (-not $To) { throw '-Export needs -To <zip>' }
    Compress-Archive -Path (Join-Path $from '*') -DestinationPath $To -Force
    "scene '$Export' written to $To"
}
elseif ($Import) {
    if (-not $As) { throw '-Import needs -As <name>' }
    Assert-Name $As
    $dest = Join-Path $scenes $As
    if (Test-Path $dest) { throw "scene '$As' exists already" }
    $tmp = Join-Path $scenes ".import-$PID"
    Expand-Archive -Path $Import -DestinationPath $tmp -Force
    # Only <title id>\saves\... is a scene; anything else in the ZIP is refused.
    $bad = Get-ChildItem $tmp -Recurse -File | Where-Object {
        $rel = $_.FullName.Substring($tmp.Length + 1)
        $rel -notmatch '^[0-9A-Fa-f]{8}\\saves\\'
    }
    if ($bad) { Remove-Item $tmp -Recurse -Force; throw "not a scene: the ZIP holds files outside <title id>\saves ($($bad[0].Name))" }
    Rename-Item $tmp $As
    "scene '$As' imported"
}
else {
    if (-not (Test-Path $scenes)) { 'no scenes kept yet (-Keep <name>)'; return }
    Get-ChildItem $scenes -Directory | Where-Object { $_.Name -notlike '.import-*' } | Sort-Object LastWriteTime | ForEach-Object {
        $bytes = (Get-ChildItem $_.FullName -Recurse -File | Measure-Object Length -Sum).Sum
        '{0,-32} {1:yyyy-MM-dd HH:mm}  {2,6:N0} KB' -f $_.Name, $_.LastWriteTime, ($bytes / 1KB)
    }
}
