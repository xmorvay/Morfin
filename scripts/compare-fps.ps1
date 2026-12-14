param(
    [Parameter(Mandatory, Position=0)]
    [string[]] $Path,
    [ValidateRange(0, 1000000)]
    [int] $MinDraws = 3001
)

# Compare logged intervals, not individual or generated frames.
foreach ($file in $Path) {
    $samples = @(
        foreach ($line in Get-Content -LiteralPath $file -ErrorAction Stop) {
            if ($line -match '::host: ([0-9.]+) fps, .*\), ([0-9]+) draws/frame;' -and
                [int]$Matches[2] -ge $MinDraws) {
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
        MedianFPS = ($sorted[[math]::Floor($last / 2)] + $sorted[[math]::Ceiling($last / 2)]) / 2
        P05FPS = $sorted[[math]::Floor($last * 0.05)]
        P95FPS = $sorted[[math]::Floor($last * 0.95)]
        AtLeast55 = @($samples | Where-Object { $_ -ge 55 }).Count
    }
}
