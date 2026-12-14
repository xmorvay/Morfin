param(
    [Parameter(Mandatory, Position=0)]
    [string[]] $Path,
    [ValidateRange(0, 1000000)]
    [int] $MinDraws = 3001
)

# Compare logged intervals, not individual or generated frames.
foreach ($file in $Path) {
    $timing = $null
    $frames = 0L
    $durationUs = 0L
    $timed = 0
    $samples = @(
        foreach ($line in Get-Content -LiteralPath $file -ErrorAction Stop) {
            if ($line -match '::host: times between presents over (\d+) frames: .*total interval (\d+) us') {
                $timing = $Matches
                continue
            }
            if ($line -match '::host: ([0-9.]+) fps, .*\), ([0-9]+) draws/frame;') {
                $interval = $timing
                $timing = $null
                if ([int]$Matches[2] -lt $MinDraws) { continue }
                if ($interval -and [long]$interval[2] -gt 0) {
                    $frames += [long]$interval[1]
                    $durationUs += [long]$interval[2]
                    $timed++
                }
                [double]$Matches[1]
            }
        }
    )
    if (!$samples.Count) {
        Write-Warning "No matching render intervals in $file"
        continue
    }

    $sorted = @($samples | Sort-Object)
    $last = $sorted.Count - 1
    [pscustomobject]@{
        Log = Split-Path -Leaf $file
        Intervals = $samples.Count
        PresentFPS = if ($timed -eq $samples.Count) {
            [math]::Round(1e6 * $frames / $durationUs, 2)
        }
        MedianFPS = ($sorted[[math]::Floor($last / 2)] + $sorted[[math]::Ceiling($last / 2)]) / 2
        P05FPS = $sorted[[math]::Floor($last * 0.05)]
        P95FPS = $sorted[[math]::Floor($last * 0.95)]
        AtLeast55 = @($samples | Where-Object { $_ -ge 55 }).Count
    }
}
