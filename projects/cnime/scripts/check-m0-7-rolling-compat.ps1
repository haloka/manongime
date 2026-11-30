[CmdletBinding()]
param(
    [string]$PreviousCommit = '3699b60',
    [string]$CurrentCommit = '29bb057',
    [ValidateRange(1, 100)]
    [int]$Count = 2,
    [switch]$KeepBuild
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $projectRoot '..\..')).Path
$git = (Get-Command git -ErrorAction Stop).Source
$cargo = (Get-Command cargo -ErrorAction Stop).Source
$tar = (Get-Command tar -ErrorAction Stop).Source
$runId = '{0}-rolling-compat' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
$output = Join-Path $projectRoot "artifacts\m0-7\$runId"
$buildRoot = Join-Path $projectRoot "target\rolling-compat\$runId"
New-Item -ItemType Directory -Path $output,$buildRoot -Force | Out-Null

function Resolve-Commit([string]$Revision) {
    $resolved = @(& $git -C $repoRoot rev-parse "$Revision`^{commit}" 2>&1)
    if ($LASTEXITCODE -ne 0 -or $resolved.Count -ne 1 -or
        [string]$resolved[0] -notmatch '^[0-9a-f]{40}$') {
        throw "Cannot resolve commit '$Revision': $($resolved -join ' ')"
    }
    return [string]$resolved[0]
}

function Export-CnimeCommit(
    [string]$Commit,
    [string]$Destination
) {
    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    $archive = Join-Path $Destination 'source.tar'
    & $git -C $repoRoot archive `
        --format=tar `
        --output=$archive `
        $Commit `
        projects/cnime
    if ($LASTEXITCODE -ne 0) {
        throw "Could not archive CNIME commit $Commit."
    }
    & $tar -xf $archive -C $Destination
    if ($LASTEXITCODE -ne 0) {
        throw "Could not extract CNIME commit $Commit."
    }
    Remove-Item -LiteralPath $archive -Force
    return (Join-Path $Destination 'projects\cnime')
}

function Build-CnimeCommit(
    [string]$SourceRoot,
    [string]$TargetRoot
) {
    $targetBefore = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
    try {
        [Environment]::SetEnvironmentVariable('CARGO_TARGET_DIR', $TargetRoot, 'Process')
        & $cargo build `
            --manifest-path (Join-Path $SourceRoot 'Cargo.toml') `
            --release `
            --offline `
            -p ime-host-windows `
            -p cnime-tip-worker-probe
        if ($LASTEXITCODE -ne 0) {
            throw "CNIME compatibility binaries failed to build from $SourceRoot."
        }
    }
    finally {
        if ([string]::IsNullOrEmpty($targetBefore)) {
            Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        }
        else {
            [Environment]::SetEnvironmentVariable(
                'CARGO_TARGET_DIR',
                $targetBefore,
                'Process'
            )
        }
    }
    $release = Join-Path $TargetRoot 'release'
    foreach ($name in @('ime-host-windows.exe', 'cnime-tip-worker-probe.exe')) {
        if (-not (Test-Path -LiteralPath (Join-Path $release $name) -PathType Leaf)) {
            throw "Expected compatibility binary is missing: $name"
        }
    }
    return $release
}

function Start-Host(
    [string]$HostPath,
    [string]$WorkingDirectory,
    [string[]]$Arguments,
    [string]$Stem
) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $HostPath
    $start.WorkingDirectory = $WorkingDirectory
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    if (-not $process.Start()) {
        throw "Could not start $Stem."
    }
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $readyTask = $process.StandardOutput.ReadLineAsync()
    if (-not $readyTask.Wait([TimeSpan]::FromSeconds(10))) {
        $process.Kill($true)
        $process.WaitForExit()
        throw "$Stem did not become ready within 10 seconds."
    }
    $ready = $readyTask.GetAwaiter().GetResult()
    if ($ready -notmatch '^ready pipe=') {
        $process.Kill($true)
        $process.WaitForExit()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        throw "$Stem returned an invalid ready line: $ready $stderr"
    }
    return [pscustomobject]@{
        stem = $Stem
        process = $process
        ready = $ready
        stderr_task = $stderrTask
    }
}

function Complete-Host(
    [Parameter(Mandatory)]$Handle,
    [int]$TimeoutMilliseconds = 10000
) {
    $remainingTask = $Handle.process.StandardOutput.ReadToEndAsync()
    if (-not $Handle.process.WaitForExit($TimeoutMilliseconds)) {
        $Handle.process.Kill($true)
        $Handle.process.WaitForExit()
        throw "$($Handle.stem) did not exit within $TimeoutMilliseconds ms."
    }
    $remaining = $remainingTask.GetAwaiter().GetResult()
    $stderr = $Handle.stderr_task.GetAwaiter().GetResult()
    $stdout = ($Handle.ready + "`n" + $remaining).Trim()
    Set-Content `
        -LiteralPath (Join-Path $output "$($Handle.stem).stdout.txt") `
        -Value $stdout `
        -Encoding utf8
    Set-Content `
        -LiteralPath (Join-Path $output "$($Handle.stem).stderr.txt") `
        -Value $stderr `
        -Encoding utf8
    if ($Handle.process.ExitCode -ne 0) {
        throw "$($Handle.stem) failed with exit code $($Handle.process.ExitCode): $stderr"
    }
    return [pscustomobject]@{
        exit_code = $Handle.process.ExitCode
        stdout = $stdout
        stderr = $stderr
    }
}

function Invoke-Bounded(
    [string]$FilePath,
    [string[]]$Arguments,
    [string]$Stem,
    [int]$TimeoutMilliseconds = 30000
) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $FilePath
    $start.WorkingDirectory = $projectRoot
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    if (-not $process.Start()) {
        throw "Could not start $Stem."
    }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($TimeoutMilliseconds)) {
        $process.Kill($true)
        $process.WaitForExit()
        throw "$Stem exceeded $TimeoutMilliseconds ms."
    }
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    Set-Content `
        -LiteralPath (Join-Path $output "$Stem.stdout.txt") `
        -Value $stdout `
        -Encoding utf8
    Set-Content `
        -LiteralPath (Join-Path $output "$Stem.stderr.txt") `
        -Value $stderr `
        -Encoding utf8
    return [pscustomobject]@{
        exit_code = $process.ExitCode
        stdout = $stdout
        stderr = $stderr
    }
}

function Read-ProbeJson([string]$Text) {
    $line = @(
        $Text -split '\r?\n' |
            Where-Object { $_ -like '{*' } |
            Select-Object -First 1
    )
    if ($line.Count -ne 1) {
        throw 'Probe output did not contain one JSON result line.'
    }
    return $line[0] | ConvertFrom-Json
}

function Get-FileIdentity([string]$Path) {
    $item = Get-Item -LiteralPath $Path
    return [ordered]@{
        path = $item.FullName
        bytes = $item.Length
        sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $item.FullName).Hash
    }
}

function Stop-OwnedChild([Diagnostics.Process]$Process) {
    if ($null -ne $Process -and -not $Process.HasExited) {
        $Process.Kill($true)
        $Process.WaitForExit()
    }
}

$previous = Resolve-Commit $PreviousCommit
$current = Resolve-Commit $CurrentCommit
& $git -C $repoRoot merge-base --is-ancestor $previous $current
if ($LASTEXITCODE -ne 0) {
    throw "Previous commit $previous is not an ancestor of current commit $current."
}

$result = [ordered]@{
    schema = 'cnime-m071-rolling-compat-v1'
    run_id = $runId
    status = 'running'
    previous_commit = $previous
    current_commit = $current
    count = $Count
    binaries = [ordered]@{}
    gates = [ordered]@{}
    limitations = @(
        'This is a component gate using exact binaries archived from two commits.',
        'It is not the P0 Notepad, Chrome, and VS Code hot-update acceptance round.'
    )
}

$oldHost = $null
$newHost = $null
try {
    $previousSource = Export-CnimeCommit `
        $previous `
        (Join-Path $buildRoot 'previous-source')
    $currentSource = Export-CnimeCommit `
        $current `
        (Join-Path $buildRoot 'current-source')
    $previousRelease = Build-CnimeCommit `
        $previousSource `
        (Join-Path $buildRoot 'previous-target')
    $currentRelease = Build-CnimeCommit `
        $currentSource `
        (Join-Path $buildRoot 'current-target')

    $package = & (Join-Path $PSScriptRoot 'build-m0-5-model-package.ps1') |
        ConvertFrom-Json
    $runtimeRoot = [string]$package.package_directory
    $modelArguments = @(
        '--runtime', ([string]$package.runtime),
        '--model', ([string]$package.model),
        '--config', (Join-Path $runtimeRoot 'model\config.json'),
        '--vocab', (Join-Path $runtimeRoot 'model\vocab.json')
    )

    $previousHost = Join-Path $previousRelease 'ime-host-windows.exe'
    $previousProbe = Join-Path $previousRelease 'cnime-tip-worker-probe.exe'
    $currentHost = Join-Path $currentRelease 'ime-host-windows.exe'
    $currentProbe = Join-Path $currentRelease 'cnime-tip-worker-probe.exe'
    $result.binaries = [ordered]@{
        previous_host = Get-FileIdentity $previousHost
        previous_tip_worker_probe = Get-FileIdentity $previousProbe
        current_host = Get-FileIdentity $currentHost
        current_tip_worker_probe = Get-FileIdentity $currentProbe
    }

    $oldHost = Start-Host `
        $previousHost `
        $runtimeRoot `
        (@(
            '--persistent', 'true',
            '--io-timeout-ms', '1000'
        ) + $modelArguments) `
        'roll-01-old-host'
    $roll01ProbeRun = Invoke-Bounded `
        $currentProbe `
        @(
            '--expect', 'rank',
            '--count', [string]$Count,
            '--result-timeout-ms', '3000'
        ) `
        'roll-01-current-tip'
    if ($roll01ProbeRun.exit_code -ne 0) {
        throw "M071A-ROLL-01 current TIP failed: $($roll01ProbeRun.stderr)"
    }
    $roll01Probe = Read-ProbeJson $roll01ProbeRun.stdout
    if ([string]$roll01Probe.status -ne 'passed' -or
        [int]$roll01Probe.negotiated_protocol_minor -ne 0 -or
        [int]$roll01Probe.minor_fallbacks -lt 1 -or
        [string]$roll01Probe.sequence -match 'failed|protocol|unavailable') {
        throw 'M071A-ROLL-01 did not prove a successful minor-0 fallback.'
    }
    $roll01Shutdown = Invoke-Bounded `
        $previousHost `
        @(
            '--shutdown-existing', 'true',
            '--accept-timeout-ms', '2000',
            '--io-timeout-ms', '1000'
        ) `
        'roll-01-old-shutdown'
    if ($roll01Shutdown.exit_code -ne 0) {
        throw "M071A-ROLL-01 old host did not shut down: $($roll01Shutdown.stderr)"
    }
    $roll01Host = Complete-Host $oldHost
    $oldHost = $null
    if ($roll01Host.stdout -notmatch 'UnsupportedMinor\(1\)' -or
        $roll01Host.stdout -notmatch 'connection=2 status=passed') {
        throw 'M071A-ROLL-01 host log did not show minor-1 rejection then minor-0 success.'
    }
    $result.gates.'M071A-ROLL-01' = [ordered]@{
        status = 'passed'
        client_commit = $current
        server_commit = $previous
        negotiated_protocol_minor = 0
        minor_fallbacks = [int]$roll01Probe.minor_fallbacks
        rank_count = $Count
    }

    $newHost = Start-Host `
        $currentHost `
        $runtimeRoot `
        (@(
            '--connections', '1',
            '--accept-timeout-ms', '10000',
            '--io-timeout-ms', '1000'
        ) + $modelArguments) `
        'roll-02-current-host'
    $roll02ProbeRun = Invoke-Bounded `
        $previousProbe `
        @(
            '--expect', 'rank',
            '--count', [string]$Count,
            '--result-timeout-ms', '3000'
        ) `
        'roll-02-old-tip'
    if ($roll02ProbeRun.exit_code -ne 0) {
        throw "M071A-ROLL-02 previous TIP failed: $($roll02ProbeRun.stderr)"
    }
    $roll02Probe = Read-ProbeJson $roll02ProbeRun.stdout
    if ([string]$roll02Probe.status -ne 'passed' -or
        [string]$roll02Probe.sequence -match 'failed|protocol|unavailable') {
        throw 'M071A-ROLL-02 previous TIP did not complete Rank requests.'
    }
    $roll02Host = Complete-Host $newHost
    $newHost = $null
    if ($roll02Host.stdout -notmatch "health=0 rank=$Count status=passed") {
        throw 'M071A-ROLL-02 host log did not prove the expected Rank count.'
    }
    $result.gates.'M071A-ROLL-02' = [ordered]@{
        status = 'passed'
        client_commit = $previous
        server_commit = $current
        negotiated_protocol_minor = 0
        rank_count = $Count
    }
    $result.status = 'passed'
}
catch {
    $result.status = 'failed'
    $result.error = $_.Exception.Message
    throw
}
finally {
    Stop-OwnedChild $oldHost
    Stop-OwnedChild $newHost
    $result.completed_utc = [DateTime]::UtcNow.ToString('o')
    $resultPath = Join-Path $output 'result.json'
    $result | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath $resultPath -Encoding utf8
    if (-not $KeepBuild) {
        $buildRootFull = [IO.Path]::GetFullPath($buildRoot).TrimEnd('\')
        $allowedRoot = [IO.Path]::GetFullPath(
            (Join-Path $projectRoot 'target\rolling-compat')
        ).TrimEnd('\') + '\'
        if (-not $buildRootFull.StartsWith(
            $allowedRoot,
            [StringComparison]::OrdinalIgnoreCase
        )) {
            throw "Refusing to remove unexpected build path: $buildRootFull"
        }
        if (Test-Path -LiteralPath $buildRootFull) {
            Remove-Item -LiteralPath $buildRootFull -Recurse -Force
        }
    }
}

Get-Content -Raw -LiteralPath (Join-Path $output 'result.json')
