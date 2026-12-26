# 星启 Android (ARM64) 安全构建脚本（v0.6.2）
# 安全保证：绝对不在 %TEMP% 或磁盘任意位置创建 NTFS 目录联接（Junction）！
# 仅在构建期间使用内存级 `subst` 虚拟盘符绕过 NDK 中文路径问题，并在 finally 块自动卸载，
# 清理软件永远不会误删任何工程文件。

$ErrorActionPreference = "Stop"

function Invoke-Checked {
    param([string]$Label, [scriptblock]$Action)
    Write-Host "==> $Label" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed ($Label) with exit code $LASTEXITCODE"
    }
}

function Find-FreeDriveLetter {
    param([string[]]$Exclude = @())
    $used = [System.IO.DriveInfo]::GetDrives() | ForEach-Object { $_.Name.Substring(0, 1).ToUpper() }
    foreach ($c in @('X', 'Y', 'Z', 'W', 'V', 'U', 'T', 'S', 'R', 'Q')) {
        if ($c -notin $used -and $c -notin $Exclude) { return $c }
    }
    throw "No free drive letter available for temporary subst mapping"
}

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$ParentDir = Split-Path -Parent $Root
$Tools = Join-Path $Root ".tools"
$JdkHome = Join-Path $Tools "jdk17"
$GradleBin = Join-Path $Tools "gradle\bin\gradle.bat"
$SdkHome = Join-Path $Tools "android-sdk"
$NdkHome = Join-Path $SdkHome "ndk\27.2.12479018"
$NdkBin = Join-Path $NdkHome "toolchains\llvm\prebuilt\windows-x86_64\bin"

foreach ($req in @(
    (Join-Path $JdkHome "bin\java.exe"),
    $GradleBin,
    (Join-Path $NdkBin "clang.exe"),
    (Join-Path $NdkBin "llvm-readelf.exe"),
    (Join-Path $SdkHome "platforms\android-34\android.jar"),
    (Join-Path $SdkHome "build-tools\34.0.0\aapt2.exe")
)) {
    if (!(Test-Path $req)) { throw "Missing required Android build tool: $req" }
}

$CargoReal = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $ParentDir "aola\.tools\cargo" }
$RustupReal = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $ParentDir "aola\.tools\rustup" }
if (!(Test-Path (Join-Path $CargoReal "bin\cargo.exe"))) {
    throw "Missing cargo.exe at $CargoReal\bin\cargo.exe"
}

$WsDrive = Find-FreeDriveLetter
$CargoDrive = Find-FreeDriveLetter -Exclude @($WsDrive)

subst "${WsDrive}:" $Root
if ($LASTEXITCODE -ne 0) { throw "subst ${WsDrive}: failed" }
subst "${CargoDrive}:" (Split-Path -Parent $CargoReal)
if ($LASTEXITCODE -ne 0) { subst "${WsDrive}:" /D; throw "subst ${CargoDrive}: failed" }

try {
    $WsA = "${WsDrive}:\"
    $ToolsA = "${WsDrive}:\.tools"
    $NdkA = "$ToolsA\android-sdk\ndk\27.2.12479018"
    $NdkBinA = "$NdkA\toolchains\llvm\prebuilt\windows-x86_64\bin"
    $CargoA = "${CargoDrive}:\cargo"
    $RustupA = "${CargoDrive}:\rustup"

    $env:CARGO_HOME = $CargoA
    $env:RUSTUP_HOME = $RustupA
    $env:PATH = "$CargoA\bin;$NdkBinA;$env:PATH"

    # UTF-8 response-file linker shim inside workspace .tools (no %TEMP% junctions)
    $ShimDir = "$ToolsA\linker-shim"
    New-Item -ItemType Directory -Force -Path $ShimDir | Out-Null
    $ClangLib = (Get-ChildItem "$NdkA\toolchains\llvm\prebuilt\windows-x86_64\lib\clang" -Directory | Select-Object -First 1).FullName
    $UnwindDir = "$ClangLib\lib\linux\aarch64"

    $CargoToolsReal = Split-Path -Parent $CargoReal
    $ShimPs1 = "$ShimDir\ndk-linker.ps1"
    $ShimCmd = "$ShimDir\ndk-linker.cmd"
    @"
param([Parameter(ValueFromRemainingArguments=`$true)][string[]]`$LinkArgs)
`$clang = "$NdkBinA\aarch64-linux-android26-clang.cmd"
`$rootReal = "$Root"
`$cargoToolsReal = "$CargoToolsReal"
`$newArgs = New-Object System.Collections.Generic.List[string]
foreach (`$a in `$LinkArgs) {
    if (`$a.StartsWith('@')) {
        `$f = `$a.Substring(1)
        if (Test-Path `$f) {
            `$raw = [System.IO.File]::ReadAllBytes(`$f)
            `$text = [System.Text.Encoding]::UTF8.GetString(`$raw)
            `$rEsc = `$rootReal.Replace('\', '\\')
            `$cEsc = `$cargoToolsReal.Replace('\', '\\')
            `$text = `$text.Replace(`$rEsc, "${WsDrive}:\\").Replace(`$rootReal, "${WsDrive}:").Replace(`$rootReal.Replace('\', '/'), "${WsDrive}:/")
            `$text = `$text.Replace(`$cEsc, "${CargoDrive}:\\").Replace(`$cargoToolsReal, "${CargoDrive}:").Replace(`$cargoToolsReal.Replace('\', '/'), "${CargoDrive}:/")
            [System.IO.File]::WriteAllText(`$f, `$text, (New-Object System.Text.UTF8Encoding(`$false)))
        }
    }
    `$a2 = `$a.Replace(`$rootReal, "${WsDrive}:").Replace(`$cargoToolsReal, "${CargoDrive}:")
    `$newArgs.Add(`$a2)
}
`$newArgs.Add("-L$UnwindDir")
`$newArgs.Add("-lunwind")
& `$clang @newArgs
exit `$LASTEXITCODE
"@ | Set-Content -Path $ShimPs1 -Encoding UTF8

    @"
@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "$ShimPs1" %*
exit /b %ERRORLEVEL%
"@ | Set-Content -Path $ShimCmd -Encoding ASCII

    # 1. Generate 25 FPS offline benchmark SWF
    $BenchSwf = "${WsDrive}:\android-app\app\src\main\assets\bench_motion.swf"
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $BenchSwf) | Out-Null
    if (Test-Path "${WsDrive}:\bench\motion.cjs") {
        Invoke-Checked "Generate bench_motion.swf" {
            node "${WsDrive}:\bench\motion.cjs" $BenchSwf
        }
    }

    # 2. Build Rust ARM64 cdylib with 16 KB page-size alignment
    $env:CARGO_TARGET_DIR = "${WsDrive}:\target"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ShimCmd
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_AR = "$NdkBinA\llvm-ar.exe"
    $env:CC_aarch64_linux_android = "$NdkBinA\aarch64-linux-android26-clang.cmd"
    $env:CXX_aarch64_linux_android = "$NdkBinA\aarch64-linux-android26-clang++.cmd"
    $env:AR_aarch64_linux_android = "$NdkBinA\llvm-ar.exe"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS = "-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384"
    $env:CARGO_PROFILE_RELEASE_LTO = "thin"
    $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "4"

    Push-Location "${WsDrive}:\upstream\ruffle"
    try {
        Invoke-Checked "Cargo build ARM64 libxingqi_android.so" {
            cargo build --release --target aarch64-linux-android -p xingqi_android
        }
    } finally {
        Pop-Location
    }

    $JniDir = "${WsDrive}:\android-app\app\src\main\jniLibs\arm64-v8a"
    New-Item -ItemType Directory -Force -Path $JniDir | Out-Null
    Copy-Item -Force "${WsDrive}:\target\aarch64-linux-android\release\libxingqi_android.so" "$JniDir\libxingqi_android.so"
    Copy-Item -Force "$NdkA\toolchains\llvm\prebuilt\windows-x86_64\sysroot\usr\lib\aarch64-linux-android\libc++_shared.so" "$JniDir\libc++_shared.so"

    # 3. Verify 16 KB (0x4000) LOAD segment alignment for ALL native libraries
    $ReadElf = "$NdkBinA\llvm-readelf.exe"
    foreach ($lib in Get-ChildItem $JniDir -Filter "*.so") {
        $out = & $ReadElf -l $lib.FullName 2>&1
        if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on $($lib.Name)" }
        foreach ($line in ($out | Select-String "^\s*LOAD\s+")) {
            if ($line.Line -notmatch "0x4000\s*$" -and $line.Line -notmatch "0x10000\s*$") {
                throw "16 KB alignment check FAILED for $($lib.Name): $($line.Line)"
            }
        }
        Write-Host "16 KB LOAD alignment OK: $($lib.Name)" -ForegroundColor Green
    }

    # 4. Assemble ARM64 APK via Gradle
    $env:JAVA_HOME = "$ToolsA\jdk17"
    $env:ANDROID_HOME = "$ToolsA\android-sdk"
    $env:ANDROID_SDK_ROOT = "$ToolsA\android-sdk"
    $env:GRADLE_USER_HOME = "$ToolsA\gradle-home"

    Push-Location "${WsDrive}:\android-app"
    try {
        Invoke-Checked "Gradle :app:assembleRelease" {
            & "$ToolsA\gradle\bin\gradle.bat" :app:assembleRelease --no-daemon
        }
    } finally {
        Pop-Location
    }

    $ApkOut = "${WsDrive}:\android-app\app\build\outputs\apk\release\app-release.apk"
    if (!(Test-Path $ApkOut)) { throw "Expected APK not found: $ApkOut" }

    $DistDir = "${WsDrive}:\dist-apk"
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    $DstApk = "$DistDir\XingQi-AolaLauncher-Android-arm64-v0.8.0.apk"
    Copy-Item -Force $ApkOut $DstApk

    $ApkSigner = "$ToolsA\android-sdk\build-tools\34.0.0\apksigner.bat"
    if (Test-Path $ApkSigner) {
        Invoke-Checked "Verify APK signature (apksigner)" {
            & $ApkSigner verify --print-certs $DstApk
        }
    }

    $Hash = (Get-FileHash $DstApk -Algorithm SHA256).Hash
    $SizeMB = [math]::Round((Get-Item $DstApk).Length / 1MB, 2)
    Write-Host "BUILD_COMPLETE: $DstApk ($SizeMB MB) SHA256=$Hash" -ForegroundColor Green
} finally {
    subst "${WsDrive}:" /D 2>$null | Out-Null
    subst "${CargoDrive}:" /D 2>$null | Out-Null
}
