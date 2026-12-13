#requires -Version 5.1

<#
.SYNOPSIS
Runs the local runtime and launcher checks without packaging or launching the game.
.PARAMETER Scope
Runtime runs the core library and CLI tests. Launcher builds the UI and tests
the native launcher. Full (the default) runs both.
.EXAMPLE
.\scripts\check.ps1 -Scope Runtime
.EXAMPLE
.\scripts\check.ps1 -Scope Launcher
#>
[CmdletBinding()]
param(
    [ValidateSet('Runtime', 'Launcher', 'Full')]
    [string]$Scope = 'Full'
)

$ErrorActionPreference = 'Stop'

function Invoke-Check([string]$Program, [string[]]$Arguments) {
    Write-Host "[$PWD] $Program $($Arguments -join ' ')"
    # Windows PowerShell treats redirected native progress on stderr as errors.
    # Clear the previous status so a process that fails to start cannot pass.
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = $null
    & $Program @Arguments
    if ($null -eq $global:LASTEXITCODE) { throw "Could not run $Program." }
    if ($global:LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') failed with exit code $global:LASTEXITCODE."
    }
}

$repo = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$cargo = (Get-Command cargo -CommandType Application | Select-Object -First 1).Source
Push-Location -LiteralPath $repo
try {
    if ($Scope -ne 'Launcher') {
        Invoke-Check $cargo @(
            'test', '--locked', '--lib',
            '-p', 'morfin-core', '-p', 'morfin-loader', '-p', 'morfin-pipeline', '-p', 'morfin-formats',
            '-p', 'morfin-deflate', '-p', 'morfin-opus',
            '-p', 'morfin-gpu', '-p', 'morfin-shader', '-p', 'morfin-hle', '-p', 'morfin-game', '-p', 'morfin-ultrawide'
        )
        Invoke-Check $cargo @('test', '--locked', '-p', 'morfin')
    }

    if ($Scope -ne 'Runtime') {
        Invoke-Check cmake @('-S','launcher/native','-B','target/desktop','-A','x64')
        Invoke-Check cmake @('--build','target/desktop','--config','Release','--parallel')
        $app = Start-Process -FilePath (Join-Path $repo 'target/desktop/Release/Morfin.exe') -ArgumentList '--self-test' -WindowStyle Hidden -PassThru -Wait
        if ($app.ExitCode) { throw "Launcher self test failed with code $($app.ExitCode)" }
    }
} finally {
    Pop-Location
}
Write-Host "$Scope checks passed."
