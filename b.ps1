[CmdletBinding()]
param([string]$Destination = (Join-Path (Split-Path $PSScriptRoot -Parent) 'Morfin-play'), [switch]$StageOnly)
$ErrorActionPreference = 'Stop'
function Invoke-MorfinBuildStep {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program exited with $LASTEXITCODE" }
}
$dest = [IO.Path]::GetFullPath($Destination)
if (Test-Path -LiteralPath $dest) { throw "Choose a new output folder to protect existing files. Found $dest" }
$stamp = $env:MORFIN_BUILD_ID
Push-Location $PSScriptRoot
try {
    if (!$StageOnly) {
        $env:MORFIN_BUILD_ID = "$(git rev-parse --short=12 HEAD)-$(Get-Date -Format yyyyMMddHHmmss)"
        Invoke-MorfinBuildStep cargo @('build','--locked','--release','-p','morfin','--bin','morfin')
        $icon = if ($env:MORFIN_LAUNCHER_ICON) { $env:MORFIN_LAUNCHER_ICON } else { '' }
        Invoke-MorfinBuildStep cmake @('-S','launcher/native','-B','target/desktop','-A','x64',"-DMORFIN_ICON=$icon")
        Invoke-MorfinBuildStep cmake @('--build','target/desktop','--config','Release','--parallel')
    }
    $core = 'target/release/morfin.exe'
    $launcher = 'target/desktop/Release/Morfin.exe'
    $shaders = 'target/release/shader-replace'
    foreach ($item in @($core,$launcher,$shaders)) {
        if (!(Test-Path -LiteralPath $item)) { throw "Missing $item" }
    }
    $title = Join-Path $dest 'data/7952987A'
    foreach ($sub in @('bin','bin/licenses','cache','radios','config/profiles','bin/scripts','data/7952987A')) {
        New-Item -ItemType Directory -Path (Join-Path $dest $sub) -Force | Out-Null
    }
    Copy-Item -LiteralPath $launcher -Destination (Join-Path $dest 'Morfin.exe')
    Copy-Item -LiteralPath 'launcher/native/a' -Destination (Join-Path $dest 'bin/skin') -Recurse
    Copy-Item -LiteralPath 'music' -Destination (Join-Path $dest 'music') -Recurse
    $licenses = Join-Path $dest 'bin/licenses'
    Copy-Item -LiteralPath 'LICENSE','docs/CREDITS.md' -Destination $licenses
    Copy-Item -LiteralPath 'crates/morfin-ultrawide/CREDITS.txt' -Destination (Join-Path $licenses 'ultrawide.txt')
    Copy-Item -LiteralPath 'crates/morfin-gpu/d3d12ma/LICENSE.txt','crates/morfin-gpu/d3d12ma/NOTICES.txt' -Destination $licenses
    Copy-Item -LiteralPath $core,$shaders -Destination (Join-Path $dest 'bin') -Recurse
    Copy-Item -LiteralPath 'subtitles' -Destination $dest -Recurse
    Copy-Item -LiteralPath 'keyboard/bindings-trq.ini' -Destination (Join-Path $dest 'config/bindings.ini')
    Copy-Item -LiteralPath 'launcher/native/c/Morvay.json' -Destination (Join-Path $dest 'config/profiles')
    Copy-Item -LiteralPath 'launcher/native/licenses/imgui-LICENSE.txt','launcher/native/licenses/json-LICENSE.txt' -Destination $licenses
    Copy-Item -LiteralPath 'third-party/opus-1.5.2/COPYING' -Destination (Join-Path $licenses 'opus.txt')
    Copy-Item -LiteralPath 'third-party/libdeflate-1.27/COPYING' -Destination (Join-Path $licenses 'libdeflate.txt')
    Copy-Item -LiteralPath 'scripts/get-runtimes.ps1' -Destination (Join-Path $dest 'bin/scripts')
    Copy-Item -LiteralPath 'keyboard/settings-example.ini' -Destination (Join-Path $title 'settings.ini')
    $cfg = @{ paths = @{ gameDir = '' }; profile = 'Morvay' }
    $cfg | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $dest 'config/launcher-config.json') -Encoding UTF8
    Write-Host ('[{0:HH:mm:ss}] [info] Morfin | {1} | ready' -f (Get-Date),$dest) -ForegroundColor Green
} finally {
    Pop-Location
    $env:MORFIN_BUILD_ID = $stamp
}
