#requires -Version 5.1
<#
.SYNOPSIS
    Open a local VIctory dashboard and sample a log every two seconds.
.DESCRIPTION
    Runs without a server. The temporary dashboard contains a raw, reversible
    copy of the last 512 KiB of the log. Press Ctrl+C to stop and clean up.
    -NoGpu skips nvidia-smi. -NoOpen prints the local path without opening it.
    -Samples 0 runs continuously. -Keep leaves the files for inspection.
.EXAMPLE
    .\Watch-VIctory.ps1 -Log .\stderr.log -NoGpu -NoOpen -Samples 2 -Keep
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [ValidateNotNullOrEmpty()][string]$Log,
    [switch]$NoOpen,
    [switch]$NoGpu,
    [ValidateRange(0, 2147483647)][int]$Samples = 0,
    [switch]$Keep
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-VictoryWindow([string]$Path, $Previous) {
    $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
    $file = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, $share)
    try {
        $created = [IO.File]::GetCreationTimeUtc($Path).Ticks
        $end = $file.Length
        $head = [byte[]]::new(256)
        $count = $file.Read($head, 0, [int][Math]::Min([long]$head.Length, $end))
        $encoding = 'utf-8'
        $invalid = $false
        if ($count -ge 2 -and $head[0] -eq 255 -and $head[1] -eq 254) {
            $encoding = 'utf-16le'
        } elseif ($count -ge 2 -and $head[0] -eq 254 -and $head[1] -eq 255) {
            $encoding = 'utf-16be'
        } else {
            # A writer can still be appending the final UTF-8 code point.
            $decoder = [Text.UTF8Encoding]::new($false, $true).GetDecoder()
            try { [void]$decoder.GetCharCount($head, 0, $count, $false) }
            catch [Text.DecoderFallbackException] { $invalid = $true }
        }
        if ($encoding -ne 'utf-8') { $end -= $end % 2 }
        $from = [Math]::Max([long]0, ($end - 512KB))
        $bytes = [byte[]]::new($end - $from)
        $file.Position = $from
        $read = 0
        while ($read -lt $bytes.Length) {
            $n = $file.Read($bytes, $read, $bytes.Length - $read)
            if ($n -eq 0) { throw [IO.IOException]::new('Log changed during read.') }
            $read += $n
        }
        # A rotated file can have the same name, length and creation time.
        # Compare a small overlap where the previous snapshot ended.
        $reset = $false
        if ($null -ne $Previous) {
            $reset = $end -lt $Previous.end -or $created -ne $Previous.created -or $encoding -ne $Previous.encoding
            $check = [int][Math]::Min([long]64, $Previous.end)
            $offset = $Previous.end - $from - $check
            if (!$reset -and $check -gt 0 -and $offset -ge 0) {
                $reset = [Convert]::ToBase64String($bytes, $offset, $check) -cne $Previous.tail
            }
        }
        $size = [Math]::Min(64, $bytes.Length)
        return [pscustomobject]@{
            created = $created
            tail = [Convert]::ToBase64String($bytes, $bytes.Length - $size, $size)
            reset = $reset
            encoding = $encoding
            invalid = $invalid
            from = $from
            end = $end
            b64 = [Convert]::ToBase64String($bytes)
        }
    } finally {
        $file.Dispose()
    }
}

function ConvertFrom-VictoryGpuCsv([string]$Row) {
    $fields = $Row.Trim().Split(',')
    $names = @('util', 'gpuUsed', 'gpuTotal', 'clock', 'temp', 'power')
    if ($fields.Length -ne $names.Length) { throw 'Unexpected nvidia-smi output.' }
    $sample = [ordered]@{}
    for ($i = 0; $i -lt $names.Length; $i++) {
        $value = 0.0
        $ok = [double]::TryParse($fields[$i], [Globalization.NumberStyles]::Float,
            [Globalization.CultureInfo]::InvariantCulture, [ref]$value)
        # Some laptop drivers do not report power. Never substitute a zero.
        $sample[$names[$i]] = if ($ok -and ![double]::IsNaN($value) -and ![double]::IsInfinity($value)) { $value } else { $null }
    }
    # A saturated card can report an unsigned wrap for memory.used.
    # Keep clock, utilization and temperature from the same poll.
    if ($null -eq $sample.gpuTotal -or $sample.gpuTotal -le 0 -or
        $sample.gpuUsed -lt 0 -or $sample.gpuUsed -gt $sample.gpuTotal) {
        $sample.gpuUsed = $null
    }
    return $sample
}

function Get-VictoryGpuSample([string]$Exe) {
    # One local query of NVIDIA GPU 0, with no settings changes.
    $process = [Diagnostics.Process]::new()
    try {
        $info = $process.StartInfo
        $info.FileName = $Exe
        $info.Arguments = '-i 0 --query-gpu=utilization.gpu,memory.used,memory.total,clocks.current.graphics,temperature.gpu,power.draw --format=csv,noheader,nounits'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        if (!$process.Start()) { throw 'nvidia-smi did not start.' }
        $output = $process.StandardOutput.ReadToEndAsync()
        [void]$process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(1400)) {
            $process.Kill()
            throw 'nvidia-smi timed out.'
        }
        if ($process.ExitCode -ne 0) { throw 'nvidia-smi could not query GPU 0.' }
        return ConvertFrom-VictoryGpuCsv $output.Result
    } finally {
        $process.Dispose()
    }
}

function Get-VictoryGpuReading([string]$Exe, [hashtable]$Retry) {
    # Skip a bounded number of polling cycles after a transient failure.
    # Never publish an old measurement with a new timestamp.
    if ($Retry.skip -gt 0) {
        $Retry.skip--
        return $null
    }
    try {
        $sample = Get-VictoryGpuSample $Exe
        $Retry.delay = 0
        return $sample
    } catch {
        if ($Retry.delay -eq 0) {
            Write-Warning "$($_.Exception.Message) The log stays live. Retrying the GPU query."
        }
        $Retry.delay = [Math]::Min(16, [Math]::Max(1, 2 * $Retry.delay))
        $Retry.skip = $Retry.delay - 1
        return $null
    }
}

function Publish-VictoryFeed([string]$Path, $Packet) {
    $json = ConvertTo-Json -InputObject $Packet -Depth 3 -Compress
    $next = "$Path.next"
    [IO.File]::WriteAllText($next, "window.victoryFeed($json);", [Text.UTF8Encoding]::new($false))
    for ($attempt = 0; ; $attempt++) {
        try {
            if ([IO.File]::Exists($Path)) {
                [IO.File]::Replace($next, $Path, "$Path.old")
            } else {
                [IO.File]::Move($next, $Path)
            }
            break
        } catch [IO.IOException] {
            if ($attempt -ge 4) { throw }
            Start-Sleep -Milliseconds 40
        }
    }
    [IO.File]::Delete("$Path.old")
}

$logPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Log)
if (![IO.File]::Exists($logPath)) { throw "Log file not found: $logPath" }
$assets = @('index.html', 'dashboard.js', 'parser.js', 'style.css')
$smi = $null
if (!$NoGpu) {
    $command = Get-Command 'nvidia-smi.exe' -CommandType Application -ErrorAction SilentlyContinue
    if ($command) { $smi = $command.Source } else { Write-Warning 'nvidia-smi unavailable. Showing log data only.' }
}
$folder = Join-Path ([IO.Path]::GetTempPath()) ('victory-monitor-' + [guid]::NewGuid().ToString('N'))
$index = Join-Path $folder 'index.html'
$feed = Join-Path $folder 'feed.js'
[void][IO.Directory]::CreateDirectory($folder)
$seq = 0
try {
    foreach ($name in $assets) {
        [IO.File]::Copy((Join-Path $PSScriptRoot $name), (Join-Path $folder $name))
    }
    $window = $null
    $unreadable = $false
    $warned = $false
    $retry = @{ delay = 0; skip = 0 }
    while ($Samples -eq 0 -or $seq -lt $Samples) {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $nv = $null
        if ($smi) {
            $nv = Get-VictoryGpuReading $smi $retry
        }
        try {
            $window = Read-VictoryWindow $logPath $window
            $unreadable = $false
        } catch [IO.IOException] {
            if ($null -eq $window -and $Samples -gt 0) { throw }
            if (!$unreadable) { Write-Warning 'Log busy or rotating. Retrying in two seconds.' }
            $unreadable = $true
        }
        if ($null -ne $window) {
            if (!$warned -and ($window.invalid -or $window.encoding -ne 'utf-8')) {
                if ($window.invalid) { Write-Warning 'Invalid UTF-8 in log header. Text may be garbled.' }
                else { Write-Warning "Detected $($window.encoding) log. Preserving the original bytes." }
                $warned = $true
            }
            $seq++
            Publish-VictoryFeed $feed ([ordered]@{
                seq = $seq
                t = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
                reset = $window.reset -and !$unreadable
                from = $window.from
                end = $window.end
                encoding = $window.encoding
                b64 = $window.b64
                nv = $nv
            })
            if ($seq -eq 1) {
                Write-Output $index
                if (!$NoOpen) { Start-Process -FilePath $index }
            }
        }
        if ($Samples -gt 0 -and $seq -ge $Samples) { break }
        $delay = 2000 - [int]$timer.ElapsedMilliseconds
        if ($delay -gt 0) { Start-Sleep -Milliseconds $delay }
    }
} finally {
    if (!$Keep -or $seq -eq 0) {
        # Delete only our known files, never an arbitrary subtree.
        foreach ($name in ($assets + @('feed.js', 'feed.js.next', 'feed.js.old'))) {
            try { [IO.File]::Delete((Join-Path $folder $name)) } catch { Write-Warning $_.Exception.Message }
        }
        try { [IO.Directory]::Delete($folder, $false) } catch { Write-Warning $_.Exception.Message }
    }
}
