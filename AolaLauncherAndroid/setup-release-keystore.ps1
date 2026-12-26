# Optional helper to generate a persistent Release Keystore for public GitHub distribution.
# Note: Switching from debug signing to a new release keystore requires uninstalling the old
# APK once on-device; after that, all future release APKs will overwrite-install seamlessly.
param(
    [string]$Alias = "xingqi-release",
    [string]$Password = ""
)
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$Keytool = Join-Path $Root ".tools\jdk17\bin\keytool.exe"
if (!(Test-Path $Keytool)) { throw "keytool not found: $Keytool" }
if ([string]::IsNullOrWhiteSpace($Password)) {
    throw "Please provide -Password <at least 8 chars> to create the release keystore."
}
$StorePath = Join-Path $Root "android-app\xingqi-release.jks"
if (Test-Path $StorePath) {
    Write-Host "Keystore already exists: $StorePath" -ForegroundColor Yellow
} else {
    & $Keytool -genkeypair -v -keystore $StorePath -storetype PKCS12 -keyalg RSA -keysize 2048 -validity 10000 -alias $Alias -storepass $Password -keypass $Password -dname "CN=XingQi AolaLauncher, OU=Mobile, O=XingQi, L=CN, ST=CN, C=CN"
    if ($LASTEXITCODE -ne 0) { throw "keytool failed" }
}
$PropsPath = Join-Path $Root "android-app\keystore.properties"
@"
storeFile=xingqi-release.jks
storePassword=$Password
keyAlias=$Alias
keyPassword=$Password
"@ | Set-Content -Path $PropsPath -Encoding ASCII
Write-Host "Configured $PropsPath. Future builds via build-android.ps1 will sign with $Alias." -ForegroundColor Green
