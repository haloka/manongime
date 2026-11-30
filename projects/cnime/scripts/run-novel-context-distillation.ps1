[CmdletBinding()]
param(
    [string]$PythonPath = '.venv-cnime-gpu\Scripts\python.exe',
    [string]$ProtocolLockPath = (
        'experiments\nextword-novel-distillation\protocol.v2.lock.json'
    ),
    [string]$OutputRoot = 'data-local\runs\novel-context-distillation',
    [string]$TeacherPath,
    [switch]$Smoke
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path

function Resolve-ProjectPath([string]$Path) {
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $projectRoot $Path))
}

function Assert-File([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required file is missing: $Path"
    }
}

$python = Resolve-ProjectPath $PythonPath
$protocol = Resolve-ProjectPath $ProtocolLockPath
$outputRootPath = Resolve-ProjectPath $OutputRoot
Assert-File $python
Assert-File $protocol

$cudaProbe = & $python -c (
    'import json, torch; print(json.dumps({' +
    '"cuda": torch.cuda.is_available(), ' +
    '"device": torch.cuda.get_device_name(0) if torch.cuda.is_available() else None}))'
)
if ($LASTEXITCODE -ne 0) { throw 'Unable to inspect the training runtime.' }
$cuda = $cudaProbe | ConvertFrom-Json
if (-not [bool]$cuda.cuda) {
    throw 'Novel context distillation requires a CUDA-enabled Python runtime.'
}

$runId = '{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID
$runDirectory = Join-Path $outputRootPath $runId
if (Test-Path -LiteralPath $runDirectory) {
    throw "Immutable distillation output already exists: $runDirectory"
}
New-Item -ItemType Directory -Path $runDirectory | Out-Null
$teacher = if ([string]::IsNullOrWhiteSpace($TeacherPath)) {
    Join-Path $runDirectory 'teacher'
} else {
    Resolve-ProjectPath $TeacherPath
}
$student = Join-Path $runDirectory 'student'
$smokeArgument = if ($Smoke) { @('--smoke') } else { @() }

$env:PYTHONPATH = Join-Path $projectRoot 'python'
$env:HF_HUB_OFFLINE = '1'
$env:TRANSFORMERS_OFFLINE = '1'
if ([string]::IsNullOrWhiteSpace($TeacherPath)) {
    & $python (Join-Path $PSScriptRoot 'train-novel-context-teacher.py') `
        --protocol-lock $protocol --out $teacher @smokeArgument
    if ($LASTEXITCODE -ne 0) { throw 'Novel context teacher training failed.' }
}
foreach ($required in @('model.pt', 'metrics.json', 'config.json', 'domains.json')) {
    Assert-File (Join-Path $teacher $required)
}

& $python (Join-Path $PSScriptRoot 'distill-novel-context-teacher.py') `
    --protocol-lock $protocol --teacher $teacher --out $student @smokeArgument
if ($LASTEXITCODE -ne 0) { throw 'Novel context student distillation failed.' }

$teacherMetricsPath = Join-Path $teacher 'metrics.json'
$studentMetricsPath = Join-Path $student 'metrics.json'
$teacherMetrics = Get-Content -Raw -LiteralPath $teacherMetricsPath | ConvertFrom-Json
$studentMetrics = Get-Content -Raw -LiteralPath $studentMetricsPath | ConvertFrom-Json
if ([bool]$studentMetrics.candidate_membership_mutation -or
    [bool]$studentMetrics.novel_test_read -or
    [bool]$studentMetrics.teacher_release_eligible -or
    -not [bool]$studentMetrics.bank_base_quantized_bytes_match) {
    throw 'Distillation isolation or immutable-base gate failed.'
}

$report = [ordered]@{
    schema = 'cnime-novel-context-distillation-run-v1'
    completed_at_utc = [DateTime]::UtcNow.ToString('o')
    run_id = $runId
    smoke_mode = [bool]$Smoke
    cuda_device = [string]$cuda.device
    teacher_status = [string]$teacherMetrics.status
    student_status = [string]$studentMetrics.status
    candidate_membership_mutation = $false
    novel_test_read = $false
    teacher_release_eligible = $false
    numeric_student_release_eligible = [bool]$studentMetrics.numeric_student_release_eligible
    product_promotion_performed = $false
    paths = [ordered]@{
        run = $runDirectory
        teacher = $teacher
        student = $student
    }
    identities = [ordered]@{
        protocol_sha256 = (Get-FileHash -LiteralPath $protocol -Algorithm SHA256).Hash
        teacher_metrics_sha256 = (Get-FileHash -LiteralPath $teacherMetricsPath -Algorithm SHA256).Hash
        student_metrics_sha256 = (Get-FileHash -LiteralPath $studentMetricsPath -Algorithm SHA256).Hash
        student_model_sha256 = [string]$studentMetrics.outputs.model.sha256
    }
    note = 'Research output only; product promotion still requires release-content, Rust parity, resource, shadow, and untouched-frozen gates.'
}
$report | ConvertTo-Json -Depth 10 |
    Set-Content -LiteralPath (Join-Path $runDirectory 'run-report.json') -Encoding utf8
Write-Output ($report | ConvertTo-Json -Depth 10 -Compress)
