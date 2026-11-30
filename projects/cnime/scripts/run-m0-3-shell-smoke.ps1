[CmdletBinding()]
param(
    [ValidateSet('M03Fixture', 'M04Lexicon')]
    [string]$CaseSet = 'M03Fixture',
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$m01ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-1'
$m03ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-3'
$m04ArtifactRoot = Join-Path $projectRoot 'artifacts\m0-4'
$runId = if ($CaseSet -eq 'M04Lexicon') {
    '{0}-windows-search-lexicon' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
} else {
    '{0}-windows-search-boundary' -f (Get-Date -Format 'yyyyMMdd-HHmmss')
}
$artifactDir = Join-Path $(if ($CaseSet -eq 'M04Lexicon') { $m04ArtifactRoot } else { $m03ArtifactRoot }) $runId
New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
. (Join-Path $PSScriptRoot 'lib\m0-1-user-language.ps1')

$hostExe = Join-Path $projectRoot 'target\release\ime-host-windows.exe'
$boundaryProbeExe = Join-Path $projectRoot 'target\release\cnime-boundary-probe.exe'
$builtDll = Join-Path $projectRoot 'target\release\ime_tip_windows.dll'
$builtLexicon = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
$lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
$deployResultPath = Join-Path $m01ArtifactRoot 'deploy-last.json'
foreach ($requiredFile in @($hostExe, $boundaryProbeExe, $builtDll, $deployResultPath)) {
    if (-not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
        throw "Missing M0.3e smoke prerequisite: $requiredFile"
    }
}

$deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
$builtHash = (Get-FileHash -LiteralPath $builtDll -Algorithm SHA256).Hash
$registeredHash = (Get-FileHash -LiteralPath $deploy.registered_dll -Algorithm SHA256).Hash
if ($deploy.status -ne 'succeeded' -or
    $deploy.dll_sha256 -ne $builtHash -or
    $registeredHash -ne $builtHash) {
    throw 'Installed TIP is not the current Release DLL. Run scripts\update-m0-1.ps1 -SkipBuild first.'
}
if ($CaseSet -eq 'M04Lexicon') {
    foreach ($requiredFile in @($builtLexicon, $lexiconTool, [string]$deploy.lexicon, [string]$deploy.lexicon_manifest)) {
        if ([string]::IsNullOrWhiteSpace($requiredFile) -or
            -not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
            throw "Missing M0.4 Search smoke prerequisite: $requiredFile"
        }
    }
    $builtLexiconHash = (Get-FileHash -LiteralPath $builtLexicon -Algorithm SHA256).Hash
    $installedLexiconHash = (Get-FileHash -LiteralPath ([string]$deploy.lexicon) -Algorithm SHA256).Hash
    $installedManifestHash = (Get-FileHash -LiteralPath ([string]$deploy.lexicon_manifest) -Algorithm SHA256).Hash
    if ($installedLexiconHash -ne $builtLexiconHash -or
        $installedLexiconHash -ne [string]$deploy.lexicon_sha256 -or
        $installedManifestHash -ne [string]$deploy.lexicon_manifest_sha256) {
        throw 'Installed M0.4 lexicon payload is not the current validated asset.'
    }
    & $lexiconTool inspect --model ([string]$deploy.lexicon)
    if ($LASTEXITCODE -ne 0) {
        throw 'Installed M0.4 lexicon validation failed.'
    }
}
$userLanguage = Get-CnimeM01UserLanguageStatus
if (-not $userLanguage.tip_present -or $userLanguage.tip_occurrences -ne 1) {
    throw 'CNIME is not present exactly once in the current user input-method list. Run scripts\update-m0-1.ps1 -SkipBuild first.'
}

if ($null -eq ('CnimeM03ShellDiagnosticMapping' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading;

public sealed class CnimeM03ShellDiagnosticMapping : IDisposable
{
    private const uint PageReadWrite = 0x04;
    private const uint FileMapWrite = 0x0002;
    private const uint FileMapRead = 0x0004;
    private const int WordCount = 16;
    private const int ErrorAlreadyExists = 183;
    private IntPtr handle;
    private IntPtr view;

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Length;
        public IntPtr SecurityDescriptor;
        [MarshalAs(UnmanagedType.Bool)]
        public bool InheritHandle;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileMappingW(
        IntPtr file,
        ref SecurityAttributes attributes,
        uint protection,
        uint maximumSizeHigh,
        uint maximumSizeLow,
        string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr MapViewOfFile(
        IntPtr mapping,
        uint desiredAccess,
        uint offsetHigh,
        uint offsetLow,
        UIntPtr bytesToMap);

    [DllImport("kernel32.dll")]
    private static extern bool UnmapViewOfFile(IntPtr baseAddress);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string descriptor,
        uint revision,
        out IntPtr securityDescriptor,
        out uint securityDescriptorSize);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr stringSid);

    [DllImport("userenv.dll", CharSet = CharSet.Unicode)]
    private static extern int DeriveAppContainerSidFromAppContainerName(
        string packageFamilyName,
        out IntPtr sid);

    [DllImport("advapi32.dll")]
    private static extern IntPtr FreeSid(IntPtr sid);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr memory);

    private CnimeM03ShellDiagnosticMapping(IntPtr handle, IntPtr view)
    {
        this.handle = handle;
        this.view = view;
    }

    public static CnimeM03ShellDiagnosticMapping Create(
        string packageFamilyName,
        int targetProcessId)
    {
        string packageSid = DerivePackageSid(packageFamilyName);
        string userSid = WindowsIdentity.GetCurrent().User.Value;
        string descriptor =
            "D:P(A;;GA;;;" + userSid + ")(A;;GRGW;;;" + packageSid + ")" +
            "S:(ML;;NW;;;LW)";
        IntPtr securityDescriptor;
        uint securityDescriptorSize;
        if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor,
            1,
            out securityDescriptor,
            out securityDescriptorSize))
        {
            throw new Win32Exception(
                Marshal.GetLastWin32Error(),
                "Cannot build low-integrity diagnostic ACL");
        }
        IntPtr mapping;
        try
        {
            var attributes = new SecurityAttributes
            {
                Length = Marshal.SizeOf<SecurityAttributes>(),
                SecurityDescriptor = securityDescriptor,
                InheritHandle = false
            };
            mapping = CreateFileMappingW(
                new IntPtr(-1),
                ref attributes,
                PageReadWrite,
                0,
                WordCount * sizeof(uint),
                @"Local\CNIME-M0.1-Diagnostics");
        }
        finally
        {
            LocalFree(securityDescriptor);
        }
        if (mapping == IntPtr.Zero)
        {
            throw new Win32Exception(
                Marshal.GetLastWin32Error(),
                "Cannot create shell diagnostic mapping");
        }
        if (Marshal.GetLastWin32Error() == ErrorAlreadyExists)
        {
            CloseHandle(mapping);
            throw new InvalidOperationException(
                "Another CNIME diagnostic collector is already active");
        }
        IntPtr view = MapViewOfFile(
            mapping,
            FileMapRead | FileMapWrite,
            0,
            0,
            new UIntPtr(WordCount * sizeof(uint)));
        if (view == IntPtr.Zero)
        {
            int error = Marshal.GetLastWin32Error();
            CloseHandle(mapping);
            throw new Win32Exception(error, "Cannot map shell diagnostic view");
        }
        var result = new CnimeM03ShellDiagnosticMapping(mapping, view);
        Marshal.WriteInt32(view, 12 * sizeof(uint), targetProcessId);
        Thread.MemoryBarrier();
        return result;
    }

    public uint[] ReadStable()
    {
        for (int attempt = 0; attempt < 8; attempt++)
        {
            uint before = unchecked((uint)Marshal.ReadInt32(view, 2 * sizeof(uint)));
            if ((before & 1) != 0)
            {
                Thread.Yield();
                continue;
            }
            Thread.MemoryBarrier();
            uint[] words = new uint[WordCount];
            for (int index = 0; index < WordCount; index++)
            {
                words[index] = unchecked(
                    (uint)Marshal.ReadInt32(view, index * sizeof(uint)));
            }
            Thread.MemoryBarrier();
            uint after = unchecked((uint)Marshal.ReadInt32(view, 2 * sizeof(uint)));
            if (before == after && (after & 1) == 0)
            {
                return words;
            }
        }
        return null;
    }

    private static string DerivePackageSid(string packageFamilyName)
    {
        IntPtr sid;
        int result = DeriveAppContainerSidFromAppContainerName(packageFamilyName, out sid);
        if (result < 0)
        {
            Marshal.ThrowExceptionForHR(result);
        }
        try
        {
            IntPtr stringSid;
            if (!ConvertSidToStringSidW(sid, out stringSid))
            {
                throw new Win32Exception(
                    Marshal.GetLastWin32Error(),
                    "Cannot format SearchHost package SID");
            }
            try
            {
                return Marshal.PtrToStringUni(stringSid);
            }
            finally
            {
                LocalFree(stringSid);
            }
        }
        finally
        {
            FreeSid(sid);
        }
    }

    public void Dispose()
    {
        if (view != IntPtr.Zero)
        {
            UnmapViewOfFile(view);
            view = IntPtr.Zero;
        }
        if (handle != IntPtr.Zero)
        {
            CloseHandle(handle);
            handle = IntPtr.Zero;
        }
        GC.SuppressFinalize(this);
    }
}
'@
}

function Convert-DiagnosticWords([uint32[]]$Words, [string]$Label) {
    if ($null -eq $Words -or
        $Words[0] -ne 0x4D494E43 -or
        $Words[1] -ne 2 -or
        ($Words[2] -band 1) -ne 0) {
        return $null
    }
    return [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        label = $Label
        sequence = $Words[2]
        schema_version = $Words[1]
        pid = $Words[3]
        active_objects = $Words[4]
        server_locks = $Words[5]
        key_sinks = $Words[6]
        thread_sinks = $Words[7]
        context_sinks = $Words[8]
        compositions = $Words[9]
        active_services = $Words[10]
        can_unload = ($Words[11] -eq 1)
        candidate_ui_elements = $Words[13]
        candidate_windows = $Words[14]
        pointer_captures = $Words[15]
    }
}

function Read-PassFail {
    while ($true) {
        $rawAnswer = Read-Host '结果：Y=候选列表、选词、取消均正常  N=失败'
        if ($null -eq $rawAnswer) {
            throw 'Interactive console input is unavailable; launch this smoke in a visible PowerShell window.'
        }
        $answer = $rawAnswer.Trim().ToUpperInvariant()
        if ($answer -eq 'Y') { return $true }
        if ($answer -eq 'N') { return $false }
        Write-Host '请输入 Y 或 N。' -ForegroundColor Yellow
    }
}

function Get-CurrentSearchProcess {
    $processes = @(Get-Process -Name SearchHost -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq [Diagnostics.Process]::GetCurrentProcess().SessionId })
    if ($processes.Count -ne 1) {
        throw "Expected exactly one SearchHost in the current session, found $($processes.Count)."
    }
    return $processes[0]
}

function Get-SearchSecurity([Diagnostics.Process]$Process) {
    & $boundaryProbeExe inspect --pid $Process.Id |
        Set-Content -LiteralPath $securityPath -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        throw 'Cannot inspect SearchHost security context.'
    }
    $security = Get-Content -LiteralPath $securityPath -Raw | ConvertFrom-Json
    if (-not [bool]$security.is_app_container -or
        [string]$security.integrity_name -ne 'low' -or
        [string]::IsNullOrWhiteSpace([string]$security.package_family_name)) {
        throw 'SearchHost is not the expected low-integrity AppContainer boundary.'
    }
    return $security
}

function Test-FileUnlocked([string]$Path) {
    try {
        $stream = [IO.File]::Open(
            $Path,
            [IO.FileMode]::Open,
            [IO.FileAccess]::Read,
            [IO.FileShare]::None)
        $stream.Dispose()
        return $true
    }
    catch {
        return $false
    }
}

$searchProcess = Get-CurrentSearchProcess
$securityPath = Join-Path $artifactDir 'search-security.json'
$searchSecurity = Get-SearchSecurity $searchProcess
if ($ValidateOnly) {
    [ordered]@{
        validation = 'passed'
        launches_gui = $false
        captures_input_text = $false
        search_pid = $searchProcess.Id
        search_security = $searchSecurity
        installed_dll_sha256 = $builtHash
        case_set = $CaseSet
        installed_lexicon_sha256 = if ($CaseSet -eq 'M04Lexicon') { $builtLexiconHash } else { $null }
        user_language = $userLanguage
        artifact_dir = $artifactDir
    } | ConvertTo-Json -Depth 6
    exit 0
}

$mapping = $null
$hostProcess = $null
$hostStdout = Join-Path $artifactDir 'host.stdout.txt'
$hostStderr = Join-Path $artifactDir 'host.stderr.txt'
$startedAt = Get-Date
try {
    Write-Host ''
    $title = if ($CaseSet -eq 'M04Lexicon') {
        '当码农想要个输入法 M0.4：Windows Search 系统词库冒烟'
    } else {
        '当码农想要个输入法 M0.3e：Windows Search 边界冒烟'
    }
    Write-Host $title -ForegroundColor Cyan
    Write-Host '开始前请关闭 Windows 搜索面板，并先在普通窗口切到英文或其他输入法。'
    [void](Read-Host '准备好后按 Enter')

    if ($CaseSet -eq 'M04Lexicon') {
        $previousSearchPid = $searchProcess.Id
        Stop-Process -Id $previousSearchPid -Force
        $restartDeadline = [DateTime]::UtcNow.AddSeconds(15)
        $searchProcess = $null
        while ([DateTime]::UtcNow -lt $restartDeadline) {
            $candidate = Get-Process -Name SearchHost -ErrorAction SilentlyContinue |
                Where-Object {
                    $_.SessionId -eq [Diagnostics.Process]::GetCurrentProcess().SessionId -and
                    $_.Id -ne $previousSearchPid
                } |
                Select-Object -First 1
            if ($null -ne $candidate) {
                $searchProcess = $candidate
                break
            }
            Start-Sleep -Milliseconds 100
        }
        if ($null -eq $searchProcess) {
            throw 'SearchHost did not restart after closing the previous-version cached instance.'
        }
        $searchSecurity = Get-SearchSecurity $searchProcess
    }

    $mapping = [CnimeM03ShellDiagnosticMapping]::Create(
        [string]$searchSecurity.package_family_name,
        $searchProcess.Id)
    $hostProcess = Start-Process `
        -FilePath $hostExe `
        -ArgumentList @(
            '--connections', '1',
            '--expected-client-pid', [string]$searchProcess.Id,
            '--accept-timeout-ms', '600000',
            '--io-timeout-ms', '600000'
        ) `
        -WorkingDirectory $projectRoot `
        -WindowStyle Hidden `
        -RedirectStandardOutput $hostStdout `
        -RedirectStandardError $hostStderr `
        -PassThru

    $ready = $false
    $readyDeadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $readyDeadline) {
        if ($hostProcess.HasExited) { break }
        if ((Test-Path -LiteralPath $hostStdout) -and
            ((Get-Content -LiteralPath $hostStdout -Raw -ErrorAction SilentlyContinue) -match
                'ready pipe=')) {
            $ready = $true
            break
        }
        Start-Sleep -Milliseconds 25
    }
    if (-not $ready) {
        throw 'M0.3e host did not become ready.'
    }

    Write-Host ''
    Write-Host '1. 按 Win+S 打开 Windows 搜索。'
    if ($CaseSet -eq 'M04Lexicon') {
        Write-Host '2. 切换到 CNIME，稍慢输入 shurufa；候选窗不能闪烁。完整词只能是“输入法”，随后是单字，不能出现任意拼接词。按 Space，只提交一次“输入法”。'
        Write-Host '3. 再输入 xianjin；列表前部必须含“现金、先进、现今、陷进、献金”，第 6 项是单字“先”。按数字 6 后必须显示“先jin”且候选仍在；再按 Space，只提交“先进”。'
        Write-Host '4. 再输入 bendimoxing；首项必须是“本地模型”。按 Esc，拼音和候选列表一起消失。'
    }
    else {
        Write-Host '2. 切换到 CNIME，输入 nihao；必须看见含“你好、你号、泥豪”的候选列表。'
        Write-Host '3. 按 Down 再按 Space；必须只提交第二候选“你号”，候选列表随即消失。'
        Write-Host '4. 再输入 nihao，按 Esc；原始拼音和候选列表必须一起消失。'
    }
    Write-Host '5. 切回英文或其他输入法，关闭搜索面板，再回到这里选择 Y/N。'
    $manualPassed = Read-PassFail
    if (-not $manualPassed) {
        throw 'Windows Search basic-input smoke was marked failed.'
    }

    $operationalQuiescent = $null
    $diagnosticDeadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $diagnosticDeadline) {
        $snapshot = Convert-DiagnosticWords ($mapping.ReadStable()) 'after-shell-deactivate'
        if ($null -ne $snapshot -and
            [int]$snapshot.pid -eq $searchProcess.Id -and
            [int]$snapshot.active_objects -le 1 -and
            [int]$snapshot.server_locks -eq 0 -and
            [int]$snapshot.key_sinks -eq 0 -and
            [int]$snapshot.thread_sinks -eq 0 -and
            [int]$snapshot.context_sinks -eq 0 -and
            [int]$snapshot.compositions -eq 0 -and
            [int]$snapshot.active_services -eq 0 -and
            [int]$snapshot.candidate_ui_elements -eq 0 -and
            [int]$snapshot.candidate_windows -eq 0 -and
            [int]$snapshot.pointer_captures -eq 0 -and
            (([int]$snapshot.active_objects -eq 0 -and [bool]$snapshot.can_unload) -or
             ([int]$snapshot.active_objects -eq 1 -and -not [bool]$snapshot.can_unload))) {
            $operationalQuiescent = $snapshot
            break
        }
        Start-Sleep -Milliseconds 50
    }
    if ($null -eq $operationalQuiescent) {
        $last = Convert-DiagnosticWords ($mapping.ReadStable()) 'diagnostic-timeout'
        $last | ConvertTo-Json -Depth 4 |
            Set-Content -LiteralPath (Join-Path $artifactDir 'last-diagnostic.json') -Encoding utf8
        throw 'SearchHost TIP diagnostics did not reach operational quiescence.'
    }
    $operationalQuiescent | ConvertTo-Json -Depth 4 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'final-diagnostic.json') -Encoding utf8
    $lexiconUnlocked = if ($CaseSet -eq 'M04Lexicon') {
        Test-FileUnlocked ([string]$deploy.lexicon)
    } else {
        $null
    }

    $hostLogDeadline = [DateTime]::UtcNow.AddSeconds(2)
    do {
        $hostText = Get-Content -LiteralPath $hostStdout -Raw -ErrorAction SilentlyContinue
        if ($hostText -match '(?m)^connection=\d+ client_pid=' -or $hostProcess.HasExited) {
            break
        }
        Start-Sleep -Milliseconds 25
    } while ([DateTime]::UtcNow -lt $hostLogDeadline)
    $pipeOutcome = $null
    $clientPid = 0
    $hostExitCode = $null
    $hostTerminatedByCollector = $false
    if ($hostText -match '(?m)^connection=\d+ client_pid=(\d+)') {
        $clientPid = [int]$Matches[1]
        if (-not $hostProcess.WaitForExit(10000)) {
            throw 'SearchHost connected but did not Cancel within 10 seconds after Deactivate.'
        }
        $hostProcess.Refresh()
        $hostExitCode = $hostProcess.ExitCode
        if ($hostExitCode -ne 0 -or
            $clientPid -ne $searchProcess.Id -or
            $hostText -notmatch 'health=1 status=passed') {
            throw 'SearchHost IPC connected but failed Health, identity, or Cancel checks.'
        }
        $pipeOutcome = 'reachable'
    }
    else {
        if ($hostProcess.HasExited) {
            $hostProcess.Refresh()
            throw "Host exited before any SearchHost connection: $($hostProcess.ExitCode)"
        }
        Stop-Process -Id $hostProcess.Id -Force
        [void]$hostProcess.WaitForExit(5000)
        $hostProcess.Refresh()
        $hostExitCode = $hostProcess.ExitCode
        $hostTerminatedByCollector = $true
        $pipeOutcome = 'unreachable-basic-input-passed'
    }

    $searchProcess.Refresh()
    if ($searchProcess.HasExited) {
        throw 'SearchHost exited during the basic-input degradation smoke.'
    }
    $file = Get-Item -LiteralPath $searchProcess.Path
    $result = [ordered]@{
        status = 'passed'
        slice = if ($CaseSet -eq 'M04Lexicon') {
            'M0.4-real-windows-search-system-lexicon'
        } else {
            'M0.3e-real-windows-search-boundary'
        }
        case_set = $CaseSet
        manual_basic_input_passed = $true
        scenario = if ($CaseSet -eq 'M04Lexicon') {
            'shurufa -> exact words plus single fallback without flicker; xianjin -> multi-whole list -> 先jin -> 先进; bendimoxing -> 本地模型 -> Escape'
        } else {
            'nihao -> visible [你好,你号,泥豪]; Down+Space -> 你号; nihao -> Escape'
        }
        text_captured = $false
        search_process = [ordered]@{
            pid = $searchProcess.Id
            executable = $searchProcess.Path
            file_version = $file.VersionInfo.FileVersion
            product_version = $file.VersionInfo.ProductVersion
            security = $searchSecurity
            alive_after_smoke = -not $searchProcess.HasExited
        }
        pipe_outcome = $pipeOutcome
        pipe_client_pid = $clientPid
        host_exit_code = $hostExitCode
        host_terminated_by_collector = $hostTerminatedByCollector
        observation_seconds = [Math]::Round(((Get-Date) - $startedAt).TotalSeconds, 3)
        final_diagnostics_operationally_quiescent = $true
        final_diagnostics_module_unloadable = [bool]$operationalQuiescent.can_unload
        shell_retained_com_objects = [int]$operationalQuiescent.active_objects
        shell_retention_policy = 'SearchHost may retain at most one inactive COM object; all operational resources must be zero.'
        final_diagnostics = $operationalQuiescent
        installed_dll = [string]$deploy.registered_dll
        installed_dll_sha256 = $builtHash
        installed_lexicon = if ($CaseSet -eq 'M04Lexicon') { [string]$deploy.lexicon } else { $null }
        installed_lexicon_sha256 = if ($CaseSet -eq 'M04Lexicon') { $builtLexiconHash } else { $null }
        installed_lexicon_unlocked_after_deactivate = $lexiconUnlocked
        user_language = $userLanguage
        artifact_dir = $artifactDir
    }
    $result | ConvertTo-Json -Depth 8 |
        Set-Content -LiteralPath (Join-Path $artifactDir 'result.json') -Encoding utf8
    Write-Host ''
    Write-Host (
        "{0} Windows Search 冒烟通过；增强 IPC 结果：{1}；Shell 缓存 COM 对象：{2}" -f
        $(if ($CaseSet -eq 'M04Lexicon') { 'M0.4' } else { 'M0.3e' }),
        $pipeOutcome,
        $operationalQuiescent.active_objects
    ) -ForegroundColor Green
    Write-Output ($result | ConvertTo-Json -Depth 8 -Compress)
}
catch {
    $_ | Out-String | Set-Content -LiteralPath (Join-Path $artifactDir 'failure.txt') -Encoding utf8
    Write-Host ''
    Write-Host "$CaseSet Windows Search 冒烟失败：$($_.Exception.Message)" -ForegroundColor Red
    Write-Host "证据目录：$artifactDir"
    [void](Read-Host '按 Enter 关闭本窗口')
    exit 1
}
finally {
    if ($null -ne $mapping) {
        $mapping.Dispose()
    }
    if ($null -ne $hostProcess -and -not $hostProcess.HasExited) {
        Stop-Process -Id $hostProcess.Id -Force -ErrorAction SilentlyContinue
    }
}
