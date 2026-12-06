#Requires -Version 7.0
[CmdletBinding()]
param([string]$FixtureRoot = (Join-Path (Split-Path $PSScriptRoot) 'dist\perf-fixtures'))
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$culture = [Globalization.CultureInfo]::InvariantCulture
function Number([double]$value) { $value.ToString('0.00', $culture) }
function MiB([long]$value) { Number ($value / 1MB) }
$cases = foreach ($count in 5000,100000) {
    $path = Join-Path (Join-Path $FixtureRoot $count) 'measurement.json'
    if (!(Test-Path -LiteralPath $path)) { throw "Missing measured result: $path" }
    $item = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
    if ($item.Records -ne $count -or !$item.Success) { throw "Incomplete measurement: $path" }
    if ($item.HiddenElapsedMilliseconds -lt 60000) { throw "Hidden interval under 60 s: $path" }
    if ($item.HiddenCpuDeltaMilliseconds -lt 0) { throw "Invalid CPU delta: $path" }
    $item
}
if ($cases[0].SHA256 -ne $cases[1].SHA256) { throw 'Measured executables differ.' }
$rows = @(
    @{ Name='启动到第一帧 (ms)'; Values=@(foreach($m in $cases){ Number $m.FirstFrameMilliseconds }) },
    @{ Name='显示：Working Set (MiB)'; Values=@(foreach($m in $cases){ MiB $m.Visible.WorkingSetBytes }) },
    @{ Name='显示：Private Bytes (MiB)'; Values=@(foreach($m in $cases){ MiB $m.Visible.PrivateBytes }) },
    @{ Name='隐藏 60 秒：Working Set (MiB)'; Values=@(foreach($m in $cases){ MiB $m.Hidden.WorkingSetBytes }) },
    @{ Name='隐藏 60 秒：Private Bytes (MiB)'; Values=@(foreach($m in $cases){ MiB $m.Hidden.PrivateBytes }) },
    @{ Name='隐藏期间 CPU 增量 (ms)'; Values=@(foreach($m in $cases){ Number $m.HiddenCpuDeltaMilliseconds }) },
    @{ Name='隐藏实际采样间隔 (ms)'; Values=@(foreach($m in $cases){ Number $m.HiddenElapsedMilliseconds }) },
    @{ Name='Win+V 到首帧 (ms)'; Values=@(foreach($m in $cases){ Number $m.SummonMilliseconds }) },
    @{ Name='搜索到结果绘出，含防抖 (ms)'; Values=@(foreach($m in $cases){ Number $m.SearchMilliseconds }) }
)
'| 指标 | 5,000 条 | 100,000 条 |'
'| --- | ---: | ---: |'
foreach ($row in $rows) { '| {0} | {1} | {2} |' -f $row.Name,$row.Values[0],$row.Values[1] }
