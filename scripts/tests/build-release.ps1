# Run with Windows PowerShell. Exercises the real packager without Cargo, DXC or NSIS.
$ErrorActionPreference = 'Stop'
$temp = [IO.Path]::GetTempPath()
$fixture = Join-Path $temp ('morfin-package-[local]-' + [guid]::NewGuid().ToString('N'))
$packager = Join-Path $fixture 'scripts\build-release.ps1'
$target = Join-Path $fixture 'target'

function Set-FixtureFile([string]$Name, [string]$Content) {
    $path = Join-Path $fixture $Name
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    [IO.File]::WriteAllText($path, $Content)
}

# No commits needed. Leave status to Git so the test exercises its real porcelain output.
function git {
    if ($args[2] -eq 'rev-parse') { return 'a' * 40 }
    & git.exe @args
}

function Assert-PackageFailure([string]$Pattern) {
    try {
        & $packager -TargetDir $target -SkipBuild -SkipInstaller
    } catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw }
        return
    }
    throw "Expected packaging to fail with '$Pattern'."
}

try {
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $packager))
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '..\build-release.ps1') -Destination $packager
    foreach ($file in @('docs/CREDITS.md', 'keyboard/bindings-trq.ini', 'subtitles/native/01_ui_prompts.tsv', 'subtitles/native/02_gameplay_messages.tsv', 'subtitles/native/03_world_articles.tsv', 'subtitles/native/04_missions_gameplay.tsv', 'subtitles/native/05_world_items_social.tsv', 'subtitles/native/06_story_subtitles.tsv', 'subtitles/native/07_ped_dialogue.tsv', 'subtitles/native/08_local_prompts.tsv', 'subtitles/native/LICENSE', 'subtitles/native/tr_yama.ini', 'LICENSE', 'README.md', 'scripts/get-runtimes.ps1', 'crates/morfin-ultrawide/CREDITS.txt',
        'crates/morfin-gpu/d3d12ma/LICENSE.txt', 'crates/morfin-gpu/d3d12ma/NOTICES.txt',
        'third-party/opus-1.5.2/COPYING', 'third-party/libdeflate-1.27/COPYING', 'third-party/fast-bcpack-0.2.0/LICENSE-MIT', 'third-party/fast-bcpack-0.2.0/LICENSE-APACHE', 'third-party/fast-bcpack-0.2.0/THIRD_PARTY_NOTICES.md')) {
        Set-FixtureFile $file 'fixture'
    }
    $manifest = 'launcher/native/CMakeLists.txt'
    Set-FixtureFile $manifest 'project(MorfinDesktop VERSION 1.2.3 LANGUAGES CXX RC)'
    foreach ($name in @('keyboard/settings-example.ini','launcher/native/j/launcher-config.json','launcher/native/j/Morvay.json','launcher/native/j/Morvay AMD.json','launcher/native/j/Morvay Ultra.json','launcher/native/licenses/imgui-LICENSE.txt','launcher/native/licenses/json-LICENSE.txt')) { Set-FixtureFile $name 'fixture' }
    foreach ($sound in @('arrival.wav','hover.wav','select.wav')) { Set-FixtureFile "music/$sound" 'fixture' }
    foreach ($asset in @('Morfin.ico','MonaText.ttf','MonaTitle.ttf','Oswald.ttf','fa-brands-400.ttf','fa-LICENSE.txt','oswald-OFL.txt','monasans-OFL.txt')) { Set-FixtureFile "launcher/native/f/$asset" 'fixture' }
    Set-FixtureFile 'docs/CHANGELOG.md' "## Unreleased`n## 1.2.3 - Example"
    $linux = @('linux/setup.sh', 'linux/run.sh', 'linux/common.sh', 'linux/README.md')
    foreach ($file in $linux) { Set-FixtureFile $file 'fixture' }
    Set-FixtureFile 'linux/build.sh' 'source only'
    $rust = 'crates/morfin-gpu/src/retired_shaders.rs'
    $list = 'const RETIRED: &[&str] = &['
    Set-FixtureFile $rust ($list + " // ignored`n" + '"aaaaaaaaaaaaaaaa.pixel",];')
    $shadow = '191ecaed66eea3b1.compute'
    $odName = "shader-replace/nvidia-od/$shadow.dxil"
    foreach ($shader in 'aaaaaaaaaaaaaaaa.pixel', 'bbbbbbbbbbbbbbbb.compute', $shadow) {
        Set-FixtureFile "shaders/replace/$shader.hlsl" 'fixture'
        Set-FixtureFile "target/shader-replace/$shader.dxil" ('0' * 32)
    }
    Set-FixtureFile "target/$odName" ('2' * 32)
    Set-FixtureFile 'target/shader-replace/nvidia-od/bbbbbbbbbbbbbbbb.compute.dxil' 'unrelated'
    $id = 'MORFIN-BUILD-ID:aaaaaaaaaaaa-20260101000000;'
    Set-FixtureFile 'target/x86_64-pc-windows-msvc/release/morfin.exe' $id
    Set-FixtureFile 'target/launcher/Release/Morfin.exe' $id
    & git.exe init --quiet $fixture
    if ($LASTEXITCODE) { throw 'Fixture git init failed.' }
    # Ignore only the baseline files and outputs. New inputs must remain visible.
    $baseline = Get-ChildItem -LiteralPath $fixture -Recurse -File |
        ForEach-Object { $_.FullName.Substring($fixture.Length).Replace('\', '/') }
    Set-FixtureFile '.git/info/exclude' (($baseline + '/dist/') -join "`n")
    Set-FixtureFile 'dist/MORFIN-Setup.exe' 'old installer'
    Set-FixtureFile 'dist/morfin-win64.zip' 'old zip'
    Set-FixtureFile 'dist/morfin-win64/README.md' 'old folder'
    $setup = Join-Path $fixture 'dist\MORFIN-Setup.exe'
    $zip = Join-Path $fixture 'dist\morfin-win64.zip'
    # A missing installer tool must be diagnosed before checking an absent
    # binary, even in a checkout whose name contains wildcard characters.
    $oldNsis = $env:MAKENSIS
    try {
        $env:MAKENSIS = 'missing-' + [guid]::NewGuid().ToString('N') + '.exe'
        try {
            & $packager -TargetDir (Join-Path $fixture 'missing') -SkipBuild
            throw 'Expected the installer preflight to fail.'
        } catch {
            if ($_.Exception.Message -notmatch 'MAKENSIS points to') { throw }
        }
    } finally {
        if ($null -eq $oldNsis) { Remove-Item -LiteralPath Env:MAKENSIS -ErrorAction SilentlyContinue }
        else { $env:MAKENSIS = $oldNsis }
    }

    $handle = [IO.File]::Open($setup, 'Open', 'Read', 'None')
    try { Assert-PackageFailure 'MORFIN-Setup\.exe' } finally { $handle.Dispose() }
    if ([IO.File]::ReadAllText($zip) -ne 'old zip') { throw 'Published zip with locked installer.' }
    if ([IO.File]::ReadAllText((Join-Path $fixture 'dist\morfin-win64\README.md')) -ne 'old folder') {
        throw 'Did not restore the previous folder with locked installer.'
    }
    & {
        # Dot-source only the fixture copy, in an isolated scope, to exercise
        # the real environment helper without invoking cargo, CMake or NSIS.
        . $packager -TargetDir $target -SkipBuild -SkipInstaller
        $key = 'MORFIN_FIXTURE_' + [guid]::NewGuid().ToString('N')
        try {
            Invoke-Build $fixture @{ $key = '1' } {
                if ([Environment]::GetEnvironmentVariable($key) -ne '1') { throw 'Variable not set.' }
                $LASTEXITCODE = 0
            }
            if ($null -ne [Environment]::GetEnvironmentVariable($key)) { throw 'Absent variable became empty.' }
            [Environment]::SetEnvironmentVariable($key, 'prior')
            try {
                Invoke-Build $fixture @{ $key = $null } {
                    if ($null -ne [Environment]::GetEnvironmentVariable($key)) { throw 'Variable not removed.' }
                    throw 'Simulated command failure.'
                }
                throw 'Ignored command failure.'
            } catch {
                if ($_.Exception.Message -ne 'Simulated command failure.') { throw }
            }
            if ([Environment]::GetEnvironmentVariable($key) -ne 'prior') { throw 'Variable not restored.' }
        } finally {
            Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue
        }
    }
    if (Test-Path -LiteralPath $setup) { throw 'Stale installer survived.' }
    $sums = [IO.File]::ReadAllText((Join-Path $fixture 'dist\SHA256SUMS.txt')).Trim()
    if ($sums -ne "$((Get-FileHash -LiteralPath $zip).Hash)  morfin-win64.zip") { throw 'Incorrect sums.' }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        foreach ($entry in @('music/arrival.wav','music/hover.wav','music/select.wav','bin/skin/Morfin.ico','bin/skin/fa-brands-400.ttf','bin/skin/fa-LICENSE.txt','bin/skin/MonaText.ttf','bin/defaults/bindings.ini','bin/defaults/Morvay AMD.json','bin/defaults/Morvay Ultra.json','bin/defaults/Morvay.json','licenses/D3D12MA-LICENSE.txt','licenses/D3D12MA-NOTICES.txt','licenses/opus.txt','licenses/libdeflate.txt','licenses/fast-bcpack-LICENSE-MIT.txt','licenses/fast-bcpack-LICENSE-APACHE.txt','licenses/fast-bcpack-NOTICES.txt')) {
            if (!$archive.GetEntry($entry)) { throw "Missing launcher asset $entry" }
        }
        $scripts = @($archive.Entries.FullName -like 'linux/*')
        if (Compare-Object $linux $scripts) { throw "Unexpected Linux files: $scripts" }
        $shaders = @($archive.Entries.FullName -like 'bin/shader-replace/*')
        $expected = @('bin/shader-replace/bbbbbbbbbbbbbbbb.compute.dxil', "bin/shader-replace/$shadow.dxil", "bin/$odName")
        if (Compare-Object $expected $shaders) {
            throw "Unexpected packaged shaders: $shaders"
        }
        $reader = [IO.StreamReader]::new($archive.GetEntry("bin/$odName").Open())
        try {
            if ($reader.ReadToEnd() -ne ('2' * 32)) { throw 'Wrong Blackwell shader in ZIP.' }
        } finally { $reader.Dispose() }
        $manifestEntry = $archive.GetEntry('shader-pack.sha256')
        if (!$manifestEntry) { throw 'Missing shader pack manifest.' }
        $reader = [IO.StreamReader]::new($manifestEntry.Open())
        try { $manifestLines = @($reader.ReadToEnd() -split '\r?\n' | Where-Object { $_ }) } finally { $reader.Dispose() }
        if ($manifestLines.Count -ne $shaders.Count) { throw 'Shader manifest entry count mismatch.' }
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            foreach ($line in $manifestLines) {
                if ($line -notmatch '^([0-9a-f]{64})  (.+)$') { throw "Malformed shader manifest line: $line" }
                $entryName = 'bin/shader-replace/' + $Matches[2]
                $stream = $archive.GetEntry($entryName).Open()
                try { $actual = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '').ToLowerInvariant() } finally { $stream.Dispose() }
                if ($actual -ne $Matches[1]) { throw "Shader manifest hash mismatch for $entryName." }
            }
        } finally { $sha.Dispose() }
    } finally { $archive.Dispose() }

    $odPath = Join-Path $fixture "target/$odName"
    Remove-Item -LiteralPath $odPath
    Assert-PackageFailure 'Missing shader output .*nvidia-od'
    Set-FixtureFile "target/$odName" 'short'
    Assert-PackageFailure 'nvidia-od.*incomplete or stale'
    Set-FixtureFile "target/$odName" ('0' * 32)
    Assert-PackageFailure 'identical to the optimized shader'
    Set-FixtureFile "target/$odName" ('2' * 32)
    [IO.File]::SetLastWriteTimeUtc($odPath, [DateTime]::UtcNow.AddDays(-1))
    Assert-PackageFailure 'nvidia-od.*incomplete or stale'
    Set-FixtureFile "target/$odName" ('2' * 32)
    $extra = 'dist/morfin-win64/bin/shader-replace/nvidia-od/bbbbbbbbbbbbbbbb.compute.dxil'
    Set-FixtureFile $extra 'user file'
    Assert-PackageFailure 'Move .*nvidia-od.*bbbbbbbbbbbbbbbb'
    Remove-Item -LiteralPath (Join-Path $fixture $extra)
    & $packager -TargetDir $target -SkipBuild -SkipInstaller

    Set-FixtureFile $manifest 'project(MorfinDesktop VERSION 1.2.4 LANGUAGES CXX RC)'
    Assert-PackageFailure 'Versions disagree'
    Set-FixtureFile $manifest 'project(MorfinDesktop VERSION 1.2.3 LANGUAGES CXX RC)'
    foreach ($bad in 'missing', "$list];", ($list + '"aaaaaaaaaaaaaaaa.pixel", UNKNOWN];')) {
        Set-FixtureFile $rust $bad
        Assert-PackageFailure 'RETIRED'
    }
    Set-FixtureFile $rust ($list + '"aaaaaaaaaaaaaaaa.pixel"];')
    Set-FixtureFile 'launcher/native/icon-8.png' 'unexpected'
    Assert-PackageFailure '\?\? launcher/native/icon-8\.png'
    Remove-Item -LiteralPath (Join-Path $fixture 'launcher/native/icon-8.png')
    Set-FixtureFile 'shaders/replace/local.hlsli' 'untracked'
    Assert-PackageFailure '\?\? shaders/replace/local\.hlsli'
    Set-FixtureFile 'target/shader-replace/bbbbbbbbbbbbbbbb.compute.dxil' ('1' * 32)
    Set-FixtureFile "target/shader-replace/$shadow.dxil" ('0' * 32)
    Set-FixtureFile "target/$odName" ('2' * 32)
    & $packager -TargetDir $target -SkipBuild -SkipInstaller -AllowDirty
    Write-Host 'Release packaging checks passed.'
} finally {
    if ((Test-Path -LiteralPath $fixture) -and (Resolve-Path -LiteralPath $fixture).ProviderPath -eq $fixture -and
        $fixture.StartsWith($temp, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
}
