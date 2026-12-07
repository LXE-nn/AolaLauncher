param(
    [Parameter(Mandatory)][string]$Package,
    [string]$Fixture,
    [switch]$EarlierGc,
    [switch]$ExpireIdleTextures,
    [switch]$CompactGpuMemory,
    [switch]$DisplayCache,
    [switch]$ObserveOnly,
    [ValidateSet('dx12','vulkan','gl')][string]$GraphicsBackend,
    [ValidateRange(1, 30)][int]$Minutes = 8,
    [ValidateRange(256, 8192)][int]$CommitReserveMiB = 3072
)
$ErrorActionPreference = 'Stop'
$packagePath = (Resolve-Path -LiteralPath $Package).Path
$playerPath = Join-Path $packagePath 'ruffle_desktop.exe'
if (Get-Process -Name ruffle_desktop -ErrorAction SilentlyContinue) {
    throw '请先正常退出已有的播放器。'
}
Add-Type @'
using System.Runtime.InteropServices;
public static class AolaCommitProbe {
    [StructLayout(LayoutKind.Sequential)]
    public struct Status {
        public uint Length, Load;
        public ulong TotalPhysical, AvailablePhysical, TotalCommit, AvailableCommit;
        public ulong TotalVirtual, AvailableVirtual, AvailableExtendedVirtual;
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    public static extern bool GlobalMemoryStatusEx(ref Status status);
}
'@
function Read-Memory {
    $status = [AolaCommitProbe+Status]::new()
    $status.Length = [Runtime.InteropServices.Marshal]::SizeOf($status)
    if (![AolaCommitProbe]::GlobalMemoryStatusEx([ref]$status)) { throw '无法读取 Windows 内存状态。' }
    $status
}
$reserve = $CommitReserveMiB * 1MB
if (!$ObserveOnly -and (Read-Memory).AvailableCommit -lt $reserve) { throw '剩余提交额度低于诊断阈值，未启动播放器。' }
$root = Split-Path $PSScriptRoot
$output = (New-Item -ItemType Directory -Path (Join-Path $root ("target/memory-probe-run-" + (Get-Date -Format 'yyyyMMdd-HHmmss-fff')))).FullName
$csv = Join-Path $output 'memory.csv'
Get-FileHash -LiteralPath $playerPath | Export-Csv -LiteralPath (Join-Path $output 'build.csv') -NoTypeInformation
$start = [Diagnostics.ProcessStartInfo]::new((Join-Path $packagePath 'aola-launcher.exe'))
$start.UseShellExecute = $false
$start.Environment['AOLA_MEMORY_PROBE'] = '1'
$start.Environment['AOLA_GC_EARLIER'] = if ($EarlierGc) { '1' } else { '0' }
$trimTexturePool = $ExpireIdleTextures.IsPresent -or $DisplayCache.IsPresent
$start.Environment['AOLA_IDLE_TEXTURE_EXPIRY'] = if ($trimTexturePool) { '1' } else { '0' }
$start.Environment['AOLA_COMPACT_GPU_MEMORY'] = if ($CompactGpuMemory) { '1' } else { '0' }
$start.Environment['AOLA_DISPLAY_CACHE'] = if ($DisplayCache) { '1' } else { '0' }
if ($GraphicsBackend) { $start.Environment['AOLA_DIAGNOSTIC_GRAPHICS'] = $GraphicsBackend }
@{
    observe_only = $ObserveOnly.IsPresent
    display_cache = $DisplayCache.IsPresent
    idle_texture_expiry = $trimTexturePool
    compact_gpu_memory = $CompactGpuMemory.IsPresent
    earlier_gc = $EarlierGc.IsPresent
    graphics_backend = $GraphicsBackend
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'options.json')
if ($Fixture) {
    $start.ArgumentList.Add('play')
    $start.ArgumentList.Add((Resolve-Path -LiteralPath $Fixture).Path)
    $start.Environment['LOCALAPPDATA'] = $output
}
$started = Get-Date
$launcher = [Diagnostics.Process]::Start($start)
Write-Output "capture_folder=$(Split-Path -Leaf $output) launcher=$($launcher.Id)"
$elapsed = [Diagnostics.Stopwatch]::StartNew()
$player = $null
while ($elapsed.Elapsed.TotalSeconds -lt 40 -and !$player) {
    $player = Get-Process -Name ruffle_desktop -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $playerPath -and $_.StartTime -ge $started } |
        Select-Object -First 1
    if (!$player) { Start-Sleep -Milliseconds 200 }
}
if (!$player) { throw '未发现本次诊断播放器。' }
Write-Output "player=$($player.Id)"
$closeRequested = $false
while (!$player.HasExited -and $elapsed.Elapsed.TotalMinutes -lt $Minutes) {
    $player.Refresh()
    if ($player.HasExited) { break }
    $system = Read-Memory
    [pscustomobject]@{
        time = [DateTimeOffset]::Now.ToString('o')
        pid = $player.Id
        private_bytes = $player.PrivateMemorySize64
        working_bytes = $player.WorkingSet64
        system_available_commit = $system.AvailableCommit
        system_available_physical = $system.AvailablePhysical
    } | Export-Csv -LiteralPath $csv -Append -NoTypeInformation
    if (!$ObserveOnly -and !$closeRequested -and $system.AvailableCommit -lt $reserve) {
        $closeRequested = $player.CloseMainWindow()
        if ($closeRequested) {
            $message = "$(Get-Date -Format o) 剩余提交额度低于 $CommitReserveMiB MiB，已请求正常关闭诊断窗口。"
            $message | Set-Content -LiteralPath (Join-Path $output 'low-commit.txt')
            Write-Output $message
        }
    }
    Start-Sleep -Milliseconds 400
}
if (!$player.HasExited) { Write-Output '采样时间到，播放器仍在运行。' }
