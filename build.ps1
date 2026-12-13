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
        Push-Location launcher
        try {
            Invoke-MorfinBuildStep pnpm @('install','--frozen-lockfile')
            Invoke-MorfinBuildStep pnpm @('build')
            Invoke-MorfinBuildStep cargo @('build','--locked','--release','--manifest-path','src-tauri/Cargo.toml')
        } finally { Pop-Location }
    }
    $core = 'target/release/morfin.exe'
    $launcher = 'launcher/src-tauri/target/release/morfin-launcher.exe'
    $shaders = 'target/release/shader-replace'
    foreach ($item in @($core,$launcher,$shaders)) {
        if (!(Test-Path -LiteralPath $item)) { throw "Missing $item" }
    }
    $title = Join-Path $dest 'data/7952987A'
    foreach ($sub in @('bin','docs','cache','custom-radios','data/7952987A')) {
        New-Item -ItemType Directory -Path (Join-Path $dest $sub) -Force | Out-Null
    }
    Copy-Item -LiteralPath $launcher,'LICENSE','README.md','bindings-trq.ini' -Destination $dest
    Copy-Item -LiteralPath 'docs/CREDITS.md','docs/CHANGELOG.md','docs/nvidia-read.png' -Destination (Join-Path $dest 'docs')
    Copy-Item -LiteralPath $core,$shaders -Destination (Join-Path $dest 'bin') -Recurse
    Copy-Item -LiteralPath 'subtitles' -Destination $dest -Recurse
    Copy-Item -LiteralPath 'bindings-trq.ini' -Destination (Join-Path $dest 'bindings.ini')
    Copy-Item -LiteralPath 'settings-example.ini' -Destination (Join-Path $title 'settings.ini')
    $cfg = @{
        paths = @{
            morfinExe = Join-Path $dest 'bin/morfin.exe'
            dataDir = Join-Path $dest 'data'
            cacheDir = Join-Path $dest 'cache'
            bindings = Join-Path $dest 'bindings.ini'
            shaderReplace = Join-Path $dest 'bin/shader-replace'
        }
        launch = @{ console='series-x';resolution='1920x1080';rt='hardware';perfOverlay=$true;disableNativeMods=$true;skipIntro=$false }
    }
    $cfg | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $dest 'launcher-config.json') -Encoding UTF8
    Write-Host ('[{0:HH:mm:ss}] [info] Morfin | {1} | ready' -f (Get-Date),$dest) -ForegroundColor Green
} finally {
    Pop-Location
    $env:MORFIN_BUILD_ID = $stamp
}
