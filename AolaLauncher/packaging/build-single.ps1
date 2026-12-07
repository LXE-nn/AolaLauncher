param([string]$Payload, [string]$OutputDirectory = (Join-Path (Split-Path $PSScriptRoot -Parent) 'dist-single'))
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $Payload) { $Payload = Join-Path $PSScriptRoot 'payload.zip' }
if (!(Test-Path -LiteralPath $Payload)) { throw "缺少运行时压缩包：$Payload" }

$icon = Join-Path $root 'assets/aola.ico'
$work = Join-Path $PSScriptRoot 'build'
New-Item -ItemType Directory -Force -Path $work, $OutputDirectory | Out-Null

python -m PyInstaller --noconfirm --clean --onefile --noconsole --name AolaLauncher `
    --icon $icon `
    --add-data "$Payload;." `
    --distpath $OutputDirectory `
    --workpath (Join-Path $work 'obj') `
    --specpath (Join-Path $work 'spec') `
    (Join-Path $PSScriptRoot 'launcher_stub.py')
if ($LASTEXITCODE -ne 0) { throw "PyInstaller 打包失败 ($LASTEXITCODE)" }

$exe = Get-Item (Join-Path $OutputDirectory 'AolaLauncher.exe')
"{0}  {1:N1} MB" -f $exe.FullName, ($exe.Length / 1MB)
