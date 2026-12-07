param([string]$OutputDirectory)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$dir = Join-Path $root '.tools/webview2-1.0.2903.40'
$zip = "$dir.zip"
if (!(Test-Path $zip)) {
    & curl.exe -fsSL --retry 2 'https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/1.0.2903.40/microsoft.web.webview2.1.0.2903.40.nupkg' -o $zip
    if ($LASTEXITCODE) { throw 'WebView2 SDK 下载失败' }
}
if ((Get-FileHash $zip).Hash -ne 'EF128016DD1E51C59178C827ED5B8AA3322C57AFA8675D930F8109505542AD74') { throw 'WebView2 SDK 校验失败' }
Expand-Archive -LiteralPath $zip -DestinationPath $dir -Force
if (!$OutputDirectory) { $OutputDirectory = Join-Path $root 'dist' }
$out = New-Item -Force -ItemType Directory $OutputDirectory
$core = "$dir\lib\net462\Microsoft.Web.WebView2.Core.dll"
$forms = "$dir\lib\net462\Microsoft.Web.WebView2.WinForms.dll"
Copy-Item -LiteralPath $core,$forms,"$dir/runtimes/win-x64/native/WebView2Loader.dll" -Destination $out
& "$env:SystemRoot/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /target:winexe /platform:x64 "/out:$out\aola-login.exe" "/r:$core" "/r:$forms" /r:System.Web.Extensions.dll "$PSScriptRoot\LoginWindow.cs"
if ($LASTEXITCODE) { throw '登录窗口编译失败' }
