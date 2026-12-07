$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$revision = (Get-Content -Raw ruffle-revision.txt).Trim()
$repo = 'upstream/ruffle'
function Run-Git([string[]]$Arguments) {
    & git @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Git failed ($LASTEXITCODE)" }
}
if (!(Test-Path "$repo/.git")) {
    Run-Git @('init', $repo)
    Run-Git @('-C',$repo,'remote','add','origin','https://github.com/ruffle-rs/ruffle.git')
}
Run-Git @('-C',$repo,'fetch','--depth=1','--filter=blob:none','origin',$revision)
Run-Git @('-C',$repo,'sparse-checkout','set','--no-cone','/*','!/tests/tests/')
Run-Git @('-C',$repo,'checkout','--detach',$revision)
