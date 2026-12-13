param([Alias('Profile')][ValidateSet('dev','release')][string]$BuildProfile = 'dev', [string]$OutputDirectory, [switch]$NativeMemoryProbe)
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$localCargo = Join-Path $PSScriptRoot '.tools/cargo'
if (Test-Path (Join-Path $localCargo 'bin/cargo.exe')) {
    $env:CARGO_HOME = $localCargo
    $env:RUSTUP_HOME = Join-Path $PSScriptRoot '.tools/rustup'
    $env:PATH = "$(Join-Path $localCargo 'bin');$env:PATH"
}
function Invoke-Checked($File, [string[]]$Arguments) {
    & $File @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$File failed ($LASTEXITCODE)" }
}
$ruffle = Join-Path $PSScriptRoot 'upstream/ruffle'
if (!(Test-Path "$ruffle/desktop/Cargo.toml")) { throw '需要先准备 Ruffle 源码和子模块。' }
$revision = (Get-Content -Raw ruffle-revision.txt).Trim()
if (Test-Path (Join-Path $ruffle '.git')) {
    $actual = git -C $ruffle rev-parse HEAD
    if ($LASTEXITCODE -ne 0 -or $actual -ne $revision) { throw 'Ruffle 版本与 ruffle-revision.txt 不符。' }
} else {
    Write-Warning "upstream/ruffle 缺少 .git 目录，跳过 git HEAD 与 $revision 的校验。"
}
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_INCREMENTAL = '0'
$null = New-Item -ItemType Directory -Path "$PSScriptRoot/target" -Force
Push-Location -LiteralPath "$PSScriptRoot/assets"
try {
    if (Get-Command rc.exe -ErrorAction SilentlyContinue) {
        Invoke-Checked rc.exe @('/nologo', '/fo', '../target/aola-icon.res', 'aola.rc')
    } else {
        Invoke-Checked windres.exe @('-O', 'res', '-i', 'aola.rc', '-o', '../target/aola-icon.res')
    }
} finally {
    Pop-Location
}
$env:AOLA_ICON_RES = Join-Path $PSScriptRoot 'target/aola-icon.res'
$env:AOLA_SKIP_WINRES = '1'
& "$PSScriptRoot/desktop/install.ps1"
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target'
Invoke-Checked cargo @('test','--locked')
$profileArgs = @()
$folder = 'debug'
$package = 'dist'
if ($BuildProfile -eq 'release') {
    $profileArgs = @('--release')
    $folder = 'release'
    $package = 'dist-release'
}
Invoke-Checked cargo (@('build','--locked') + $profileArgs)
Push-Location $ruffle
$savedMsvcFlags = $env:CXXFLAGS_x86_64_pc_windows_msvc
try {
    if ($IsWindows -or $env:OS -eq 'Windows_NT') {
        # libmimalloc-sys generates a UTF-8 include path in its C++ wrapper.
        $env:CXXFLAGS_x86_64_pc_windows_msvc = ("$savedMsvcFlags /utf-8").Trim()
    }
    $env:CARGO_TARGET_DIR = Join-Path $ruffle 'target'
    $desktopFeatures = if ($NativeMemoryProbe) { @('--features','aola-native-memory-probe') } else { @() }
    Invoke-Checked cargo (@('build','--locked','-p','ruffle_desktop') + $profileArgs + $desktopFeatures)
} finally {
    $env:CXXFLAGS_x86_64_pc_windows_msvc = $savedMsvcFlags
    Pop-Location
}
if ($OutputDirectory) { $package = $OutputDirectory }
$dist = New-Item -Force -ItemType Directory $package
$files = foreach ($source in @("target/$folder/aola-launcher.exe","$ruffle/target/$folder/ruffle_desktop.exe")) {
    $name = if ((Split-Path -Leaf $source) -eq 'aola-launcher.exe') { 'xingqi-launcher.exe' } else { Split-Path -Leaf $source }
    Copy-Item -LiteralPath $source -Destination (Join-Path $dist.FullName $name) -Force
    $hash = (Get-FileHash -LiteralPath $source).Hash
    if ((Get-FileHash -LiteralPath (Join-Path $dist $name)).Hash -ne $hash) { throw "打包校验失败 $name" }
    @{ name = $name; sha256 = $hash; artifactDirectory = $folder }
}
& "$PSScriptRoot/login/build.ps1" -OutputDirectory $dist.FullName
$files += @{ name = 'aola-login.exe'; sha256 = (Get-FileHash (Join-Path $dist.FullName 'aola-login.exe')).Hash; artifactDirectory = $package }
& "$PSScriptRoot/workshop/build.ps1" -OutputDirectory $dist.FullName
$files += @{ name = 'xingqi-workshop.exe'; sha256 = (Get-FileHash (Join-Path $dist.FullName 'xingqi-workshop.exe')).Hash; artifactDirectory = $package }
@{ profile = $BuildProfile; ruffle = $revision; files = $files } | ConvertTo-Json -Depth 4 | Set-Content "$dist/build-info.json" -Encoding utf8
