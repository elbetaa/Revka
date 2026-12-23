<#
  Compare Revka with Medal: how much CPU, graphics card, memory and disk each one uses.

  Run it while both apps are open (or one at a time) and play or record as you normally would.
  Every second it writes one line per app to a CSV log, and at the end a summary with the
  average and the peak of each reading, side by side.

    .\Compare-Revka-Medal.ps1                  # 60 seconds
    .\Compare-Revka-Medal.ps1 -Seconds 300 -Label "Rob Run recording"

  It reads Windows' own performance counters (the same ones Task Manager uses), through the
  names that are the same in every Windows language. Nothing is installed or changed.
#>
param(
    [int]$Seconds = 60,
    [string]$Label = "",
    [string]$OutDir = (Join-Path $PSScriptRoot "logs")
)

$ErrorActionPreference = "SilentlyContinue"

# Which processes belong to which app (names without .exe, matched from the start, any case).
$Apps = [ordered]@{
    "Revka" = @("revka", "gamekit", "framecraft")
    "Medal" = @("medal")
}

$threads = [Environment]::ProcessorCount
New-Item -ItemType Directory -Force $OutDir | Out-Null
$stamp = Get-Date -Format "yyyy-MM-dd HH-mm-ss"
$tag = if ($Label) { " - " + ($Label -replace '[\\/:*?"<>|]', '') } else { "" }
$csvPath = Join-Path $OutDir "compare $stamp$tag.csv"
$sumPath = Join-Path $OutDir "compare $stamp$tag.txt"

function App-Of([string]$name) {
    $n = ($name -replace '#\d+$', '').ToLower()
    foreach ($app in $Apps.Keys) {
        foreach ($prefix in $Apps[$app]) { if ($n.StartsWith($prefix)) { return $app } }
    }
    return $null
}

Write-Host ""
Write-Host "Comparing Revka and Medal for $Seconds seconds$(if ($Label) { " ($Label)" })."
Write-Host "Play or record as usual. Press Ctrl+C to stop early (the log so far is kept)."
Write-Host ""

$rows = New-Object System.Collections.Generic.List[object]
$seenProcs = @{}
# CPU time and disk bytes are running totals: each second's reading is the change since the last one.
$prev = @{}
$prevTime = 0
function Read-Raw {
    $raw = Get-CimInstance Win32_PerfRawData_PerfProc_Process
    $map = @{}
    foreach ($p in $raw) { if ($p.Name -ne "_Total" -and $p.Name -ne "Idle") { $map["$($p.IDProcess)"] = $p } }
    return $map
}
$prev = Read-Raw
$prevTime = [DateTime]::UtcNow.Ticks
Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine | Out-Null
Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor | Out-Null
Start-Sleep -Milliseconds 1000

try {
    for ($i = 1; $i -le $Seconds; $i++) {
        $t0 = Get-Date
        $cur = Read-Raw
        $nowTicks = [DateTime]::UtcNow.Ticks
        $secs = ($nowTicks - $prevTime) / 1e7
        $procs = foreach ($k in $cur.Keys) {
            $c = $cur[$k]; $o = $prev[$k]
            $d = if ($o) { [pscustomobject]@{
                    cpu = ([double]$c.PercentProcessorTime - [double]$o.PercentProcessorTime) / 1e7 / $secs * 100
                    rd  = ([double]$c.IOReadBytesPersec - [double]$o.IOReadBytesPersec) / $secs
                    wr  = ([double]$c.IOWriteBytesPersec - [double]$o.IOWriteBytesPersec) / $secs } }
                 else { [pscustomobject]@{ cpu = 0; rd = 0; wr = 0 } }
            [pscustomobject]@{ Name = $c.Name; IDProcess = $c.IDProcess; PercentProcessorTime = [math]::Max($d.cpu, 0)
                IOReadBytesPersec = [math]::Max($d.rd, 0); IOWriteBytesPersec = [math]::Max($d.wr, 0); WorkingSetPrivate = [double]$c.WorkingSetPrivate }
        }
        $prev = $cur; $prevTime = $nowTicks
        $engines = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine
        $gmem = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory
        $total = (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor | Where-Object Name -eq "_Total").PercentProcessorTime

        # Process id -> app
        $pidApp = @{}
        foreach ($p in $procs) {
            $app = App-Of $p.Name
            if ($app) { $pidApp[[int]$p.IDProcess] = $app; $seenProcs["$app : $($p.Name -replace '#\d+$','')"] = 1 }
        }

        $now = Get-Date -Format "HH:mm:ss"
        foreach ($app in $Apps.Keys) {
            $mine = $procs | Where-Object { $pidApp[[int]$_.IDProcess] -eq $app }
            $count = @($mine).Count
            $cpu = (($mine | Measure-Object PercentProcessorTime -Sum).Sum) / $threads
            $ram = (($mine | Measure-Object WorkingSetPrivate -Sum).Sum) / 1MB
            $rd = (($mine | Measure-Object IOReadBytesPersec -Sum).Sum) / 1MB
            $wr = (($mine | Measure-Object IOWriteBytesPersec -Sum).Sum) / 1MB

            # Graphics card: engine names look like "pid_1234_luid_..._engtype_3D".
            $byType = @{}
            foreach ($e in $engines) {
                if ($e.Name -match '^pid_(\d+)_.*engtype_(.+)$' -and $pidApp[[int]$Matches[1]] -eq $app) {
                    $type = $Matches[2]
                    $byType[$type] = $byType[$type] + [double]$e.UtilizationPercentage
                }
            }
            $g3d = [double]$byType["3D"]
            $genc = [double]($byType.Keys | Where-Object { $_ -like "VideoEncode*" } | ForEach-Object { $byType[$_] } | Measure-Object -Sum).Sum
            $gpu = if ($byType.Count) { [double](($byType.Values | Measure-Object -Maximum).Maximum) } else { 0 }
            $vram = 0
            foreach ($m in $gmem) {
                if ($m.Name -match '^pid_(\d+)_' -and $pidApp[[int]$Matches[1]] -eq $app) { $vram += [double]$m.DedicatedUsage }
            }

            $rows.Add([pscustomobject]@{
                Time           = $now
                App            = $app
                Processes      = $count
                "CPU %"        = [math]::Round($cpu, 2)
                "GPU %"        = [math]::Round([math]::Min($gpu, 100), 1)
                "GPU 3D %"     = [math]::Round($g3d, 1)
                "GPU encode %" = [math]::Round($genc, 1)
                "RAM MB"       = [math]::Round($ram, 1)
                "VRAM MB"      = [math]::Round($vram / 1MB, 1)
                "Disk read MB/s"  = [math]::Round($rd, 2)
                "Disk write MB/s" = [math]::Round($wr, 2)
                "Whole PC CPU %"  = [math]::Round($total, 1)
            })
        }
        $rows | Select-Object -Last $Apps.Count | Export-Csv -Path $csvPath -NoTypeInformation -Append -Encoding UTF8

        $r = $rows | Select-Object -Last $Apps.Count
        $line = ($r | ForEach-Object { "{0}: CPU {1,5:N1} %  GPU {2,4:N0} %  RAM {3,5:N0} MB" -f $_.App, $_."CPU %", $_."GPU %", $_."RAM MB" }) -join "   |   "
        Write-Host ("[{0,3}/{1}] {2}" -f $i, $Seconds, $line)

        $left = 1000 - ((Get-Date) - $t0).TotalMilliseconds
        if ($left -gt 0) { Start-Sleep -Milliseconds $left }
    }
}
finally {
    # Summary: average and peak of each reading, Revka next to Medal.
    $cols = "CPU %", "GPU %", "GPU 3D %", "GPU encode %", "RAM MB", "VRAM MB", "Disk read MB/s", "Disk write MB/s"
    $out = New-Object System.Collections.Generic.List[string]
    $out.Add("Revka vs Medal$(if ($Label) { " - $Label" })")
    $out.Add("$stamp, $($rows.Count / $Apps.Count) seconds, $threads CPU threads")
    $out.Add("CPU % is a share of the whole processor, like Task Manager.")
    $out.Add("")
    $hdr = "{0,-17}" -f "Reading"
    foreach ($app in $Apps.Keys) { $hdr += "{0,22}" -f "$app (avg / peak)" }
    $out.Add($hdr)
    $out.Add("-" * $hdr.Length)
    $running = @{}
    foreach ($app in $Apps.Keys) { $running[$app] = @($rows | Where-Object { $_.App -eq $app -and $_.Processes -gt 0 }).Count -gt 0 }
    foreach ($c in $cols) {
        $line = "{0,-17}" -f $c
        foreach ($app in $Apps.Keys) {
            if (-not $running[$app]) { $line += "{0,22}" -f "not running"; continue }
            $m = $rows | Where-Object App -eq $app | Measure-Object $c -Average -Maximum
            $line += "{0,22}" -f ("{0:N2} / {1:N2}" -f $m.Average, $m.Maximum)
        }
        $out.Add($line)
    }
    $out.Add("")
    $written = foreach ($app in $Apps.Keys) {
        $mb = ($rows | Where-Object App -eq $app | Measure-Object "Disk write MB/s" -Sum).Sum
        "{0} wrote about {1:N0} MB" -f $app, $mb
    }
    $out.Add(($written -join ", ") + ".")
    $out.Add("")
    $out.Add("Processes counted:")
    foreach ($k in ($seenProcs.Keys | Sort-Object)) { $out.Add("  $k") }
    $out.Add("")
    $out.Add("Every second's readings: $csvPath")

    Write-Host ""
    $out | ForEach-Object { Write-Host $_ }
    $out | Set-Content -Path $sumPath -Encoding UTF8
    Write-Host ""
    Write-Host "Summary saved to $sumPath"
}
