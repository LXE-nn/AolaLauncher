param([Parameter(Mandatory=$true)][string]$OutputDirectory)
$ErrorActionPreference='Stop'
$dest=(Resolve-Path -LiteralPath $OutputDirectory).Path
& "$env:SystemRoot/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /target:winexe /platform:x64 /codepage:65001 "/out:$dest\xingqi-workshop.exe" "/r:$dest\Microsoft.Web.WebView2.Core.dll" "/r:$dest\Microsoft.Web.WebView2.WinForms.dll" /r:System.IO.Compression.dll "/resource:$PSScriptRoot\studio.html,studio.html" "/resource:$PSScriptRoot\bridge.js,bridge.js" "$PSScriptRoot\Workshop.cs" "$PSScriptRoot\Cutin.cs"
if($LASTEXITCODE){throw '改模工坊编译失败'}