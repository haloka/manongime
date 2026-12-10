[CmdletBinding()]
param(
    [ValidateSet('Notepad')]
    [string]$HostName = 'Notepad',

    [ValidateSet('Full', 'CaretUndo', 'Lifecycle', 'M02Mouse', 'M02Display', 'M02Pacing', 'M04Lexicon', 'M04CandidateRegression')]
    [string]$CaseSet = 'Full',

    [string]$OutputRoot,

    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$m01OutputRoot = Join-Path $projectRoot 'artifacts\m0-1'
$isM04CaseSet = $CaseSet -in @('M04Lexicon', 'M04CandidateRegression')
$defaultOutputRoot = if ($CaseSet -in @('M02Mouse', 'M02Display', 'M02Pacing')) {
    Join-Path $projectRoot 'artifacts\m0-2'
} elseif ($isM04CaseSet) {
    Join-Path $projectRoot 'artifacts\m0-4'
} else {
    $m01OutputRoot
}
$deployResultPath = Join-Path $m01OutputRoot 'deploy-last.json'
$displayProbeScript = Join-Path $PSScriptRoot 'get-display-environment.ps1'
. (Join-Path $PSScriptRoot 'lib\m0-1-user-language.ps1')

if ($null -eq ('CnimeM01DiagnosticMapping' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading;

public sealed class CnimeM01DiagnosticMapping : IDisposable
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

    private CnimeM01DiagnosticMapping(IntPtr handle, IntPtr view)
    {
        this.handle = handle;
        this.view = view;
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

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr stringSid);

    [DllImport("advapi32.dll")]
    private static extern IntPtr FreeSid(IntPtr sid);

    [DllImport("userenv.dll", CharSet = CharSet.Unicode)]
    private static extern int DeriveAppContainerSidFromAppContainerName(
        string packageFamilyName,
        out IntPtr sid);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr memory);

    public static CnimeM01DiagnosticMapping Create(string packageFamilyName)
    {
        string name = @"Local\CNIME-M0.1-Diagnostics";
        string currentUserSid = WindowsIdentity.GetCurrent().User.Value;
        string packageSid = DerivePackageSid(packageFamilyName);
        string descriptor = "D:P(A;;GA;;;" + currentUserSid + ")";
        if (!String.IsNullOrWhiteSpace(packageSid))
        {
            descriptor += "(A;;GRGW;;;" + packageSid + ")";
        }
        IntPtr securityDescriptor;
        uint securityDescriptorSize;
        if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor,
            1,
            out securityDescriptor,
            out securityDescriptorSize))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot build CNIME diagnostic ACL");
        }
        IntPtr handle;
        try
        {
            var attributes = new SecurityAttributes
            {
                Length = Marshal.SizeOf<SecurityAttributes>(),
                SecurityDescriptor = securityDescriptor,
                InheritHandle = false
            };
            handle = CreateFileMappingW(
                new IntPtr(-1),
                ref attributes,
                PageReadWrite,
                0,
                WordCount * sizeof(uint),
                name);
        }
        finally
        {
            LocalFree(securityDescriptor);
        }
        if (handle == IntPtr.Zero)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot create CNIME diagnostic mapping");
        }
        int createError = Marshal.GetLastWin32Error();
        if (createError == ErrorAlreadyExists)
        {
            CloseHandle(handle);
            throw new InvalidOperationException("Another CNIME M0.1 diagnostic collector is already active");
        }
        IntPtr view = MapViewOfFile(handle, FileMapRead | FileMapWrite, 0, 0, new UIntPtr(WordCount * sizeof(uint)));
        if (view == IntPtr.Zero)
        {
            int error = Marshal.GetLastWin32Error();
            CloseHandle(handle);
            throw new Win32Exception(error, "Cannot map CNIME diagnostic view");
        }
        return new CnimeM01DiagnosticMapping(handle, view);
    }

    private static string DerivePackageSid(string packageFamilyName)
    {
        if (String.IsNullOrWhiteSpace(packageFamilyName))
        {
            return null;
        }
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
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot format Notepad package SID");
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

    public void SetTargetProcessId(int processId)
    {
        Marshal.WriteInt32(view, 12 * sizeof(uint), processId);
        Thread.MemoryBarrier();
        // A terminal or another same-user TIP can publish in the short window
        // between mapping creation and target discovery. Once the exact host
        // PID is frozen, invalidate that stale snapshot before activation.
        Thread.Sleep(20);
        for (int index = 0; index < WordCount; index++)
        {
            if (index != 12)
            {
                Marshal.WriteInt32(view, index * sizeof(uint), 0);
            }
        }
        Thread.MemoryBarrier();
    }

    public uint[] ReadStable()
    {
        for (int attempt = 0; attempt < 8; attempt++)
        {
            uint before = ReadWord(2);
            if ((before & 1) != 0)
            {
                Thread.Yield();
                continue;
            }
            Thread.MemoryBarrier();
            uint[] words = new uint[WordCount];
            for (int index = 0; index < WordCount; index++)
            {
                words[index] = ReadWord(index);
            }
            Thread.MemoryBarrier();
            uint after = ReadWord(2);
            if (before == after && (after & 1) == 0)
            {
                return words;
            }
        }
        return null;
    }

    private uint ReadWord(int index)
    {
        return unchecked((uint)Marshal.ReadInt32(view, index * sizeof(uint)));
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

function Write-JsonAtomically([string]$Path, [object]$Value) {
    $temporary = "$Path.tmp-$PID"
    $Value | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $temporary -Encoding utf8
    Move-Item -LiteralPath $temporary -Destination $Path -Force
}

function Assert-OutputRoot([string]$Path) {
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $allowed = [IO.Path]::GetFullPath($defaultOutputRoot).TrimEnd('\')
    if (-not $full.Equals($allowed, [StringComparison]::OrdinalIgnoreCase)) {
        throw "OutputRoot must be this case set's project artifact directory: $allowed"
    }
    return $full
}

function Get-InstalledState {
    if (-not (Test-Path -LiteralPath $deployResultPath -PathType Leaf)) {
        throw "Deployment record is missing: $deployResultPath"
    }
    $deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
    if ($deploy.status -ne 'succeeded' -or
        [string]::IsNullOrWhiteSpace([string]$deploy.registered_dll)) {
        throw 'The last M0.1 deployment is not recorded as succeeded'
    }

    $dll = [IO.Path]::GetFullPath([string]$deploy.registered_dll)
    $programFiles = [IO.Path]::GetFullPath($env:ProgramFiles).TrimEnd('\') + '\'
    if (-not $dll.StartsWith($programFiles, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Registered DLL is outside Program Files: $dll"
    }
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        throw "Registered DLL is missing: $dll"
    }

    $tool = Join-Path (Split-Path -Parent $dll) 'cnime-tipctl.exe'
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) {
        throw "Installed cnime-tipctl.exe is missing: $tool"
    }
    $lexiconTool = Join-Path $projectRoot 'target\release\cnime-lexicon.exe'
    $currentLexicon = Join-Path $projectRoot 'artifacts\m0-4\current\system.lexicon'
    if (-not (Test-Path -LiteralPath $lexiconTool -PathType Leaf) -or
        -not (Test-Path -LiteralPath $currentLexicon -PathType Leaf)) {
        throw 'M0.4 release lexicon inspector or current lexicon asset is missing'
    }
    if ([string]::IsNullOrWhiteSpace([string]$deploy.lexicon) -or
        [string]::IsNullOrWhiteSpace([string]$deploy.lexicon_manifest)) {
        throw 'Deployment record does not contain the M0.4 lexicon payload'
    }
    $lexicon = [IO.Path]::GetFullPath([string]$deploy.lexicon)
    $lexiconManifest = [IO.Path]::GetFullPath([string]$deploy.lexicon_manifest)
    if (-not (Split-Path -Parent $lexicon).Equals(
        (Split-Path -Parent $dll),
        [StringComparison]::OrdinalIgnoreCase
    ) -or
        -not (Split-Path -Parent $lexiconManifest).Equals(
        (Split-Path -Parent $dll),
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw 'Installed lexicon payload is not next to the registered DLL'
    }
    if (-not (Test-Path -LiteralPath $lexicon -PathType Leaf) -or
        -not (Test-Path -LiteralPath $lexiconManifest -PathType Leaf)) {
        throw 'Installed M0.4 lexicon payload is incomplete'
    }
    $lexiconHash = (Get-FileHash -LiteralPath $lexicon -Algorithm SHA256).Hash.ToUpperInvariant()
    $manifestHash = (Get-FileHash -LiteralPath $lexiconManifest -Algorithm SHA256).Hash.ToUpperInvariant()
    $currentLexiconHash = (Get-FileHash -LiteralPath $currentLexicon -Algorithm SHA256).Hash.ToUpperInvariant()
    if ($lexiconHash -ne ([string]$deploy.lexicon_sha256).ToUpperInvariant() -or
        $manifestHash -ne ([string]$deploy.lexicon_manifest_sha256).ToUpperInvariant() -or
        $lexiconHash -ne $currentLexiconHash -or
        [int]$deploy.lexicon_format_version -notin @(2, 3, 4)) {
        throw 'Installed lexicon hashes do not match the current validated M0.4 asset'
    }
    & $lexiconTool inspect --model $lexicon
    if ($LASTEXITCODE -ne 0) {
        throw 'Installed M0.4 lexicon validation failed'
    }

    $statusOutput = & $tool status --json
    if ($LASTEXITCODE -ne 0) {
        throw "Registration status failed with exit code $LASTEXITCODE"
    }
    $status = ($statusOutput -join [Environment]::NewLine) | ConvertFrom-Json
    if (-not $status.complete) {
        throw 'M0.1 registration is incomplete; run the update script before host smoke'
    }
    $userLanguage = Get-CnimeM01UserLanguageStatus
    if (-not $userLanguage.tip_present -or $userLanguage.tip_occurrences -ne 1) {
        throw 'CNIME is not present exactly once in the current user input-method list'
    }
    if (-not ([IO.Path]::GetFullPath([string]$status.path)).Equals(
        $dll,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        throw "Registered path differs from deployment record: $($status.path)"
    }

    $selfCheckOutput = & $tool self-check --dll $dll 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "Installed DLL self-check failed: $($selfCheckOutput -join ' ')"
    }

    return [ordered]@{
        deploy = $deploy
        dll = $dll
        tool = $tool
        lexicon = $lexicon
        lexicon_manifest = $lexiconManifest
        registration = $status
        user_language = $userLanguage
        dll_sha256 = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToUpperInvariant()
        tool_sha256 = (Get-FileHash -LiteralPath $tool -Algorithm SHA256).Hash.ToUpperInvariant()
        lexicon_sha256 = $lexiconHash
        lexicon_format_version = [int]$deploy.lexicon_format_version
        lexicon_manifest_sha256 = $manifestHash
    }
}

function Get-HostExecutable([string]$Name) {
    if ($Name -ne 'Notepad') {
        throw "Unsupported host: $Name"
    }
    $command = Get-Command notepad.exe -ErrorAction Stop
    $path = [IO.Path]::GetFullPath($command.Source)
    $item = Get-Item -LiteralPath $path
    $package = Get-AppxPackage -Name Microsoft.WindowsNotepad -ErrorAction SilentlyContinue |
        Sort-Object Version -Descending |
        Select-Object -First 1
    $packageFamilyName = if ($null -eq $package) {
        'Microsoft.WindowsNotepad_8wekyb3d8bbwe'
    }
    else {
        [string]$package.PackageFamilyName
    }
    return [ordered]@{
        name = 'Notepad'
        launcher_executable = $path
        launcher_file_version = [string]$item.VersionInfo.FileVersion
        launcher_product_version = [string]$item.VersionInfo.ProductVersion
        package_name = if ($null -eq $package) { $null } else { [string]$package.Name }
        package_family_name = $packageFamilyName
        package_identity_source = if ($null -eq $package) { 'notepad_product_identity_fallback' } else { 'appx_inventory' }
        package_version = if ($null -eq $package) { $null } else { [string]$package.Version }
    }
}

function Get-WindowsEnvironment {
    $currentVersion = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $cpuName = $null
    $logicalProcessors = $null
    $memoryBytes = $null
    try {
        $computer = Get-CimInstance Win32_ComputerSystem -ErrorAction Stop
        $logicalProcessors = $computer.NumberOfLogicalProcessors
        $memoryBytes = $computer.TotalPhysicalMemory
        $processor = Get-CimInstance Win32_Processor -ErrorAction Stop | Select-Object -First 1
        $cpuName = [string]$processor.Name
    }
    catch {
        $logicalProcessors = [Environment]::ProcessorCount
    }

    return [ordered]@{
        windows_kernel = "10.0.$($currentVersion.CurrentBuildNumber).$($currentVersion.UBR)"
        windows_display_version = [string]$currentVersion.DisplayVersion
        cpu = $cpuName
        logical_processors = $logicalProcessors
        memory_bytes = $memoryBytes
        rustc = ((rustc --version) -join '')
        cargo = ((cargo --version) -join '')
        target = 'x86_64-pc-windows-msvc'
        windows_sdk = '10.0.26100.0'
        windows_crate = '0.62.2'
    }
}

function Wait-ForNotepadProcess(
    [System.Diagnostics.Process]$StartedProcess,
    [int[]]$ExistingIds,
    [DateTime]$StartedAfter
) {
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    $fallback = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $StartedProcess.Refresh()
            if (-not $StartedProcess.HasExited) {
                $fallback = $StartedProcess
                if ($StartedProcess.MainWindowHandle -ne 0) {
                    return $StartedProcess
                }
            }
        }
        catch {
            # Fall through to process discovery for packaged/current Notepad behavior.
        }

        $candidates = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue |
            Where-Object {
                $_.Id -notin $ExistingIds -and
                $_.StartTime.ToUniversalTime() -ge $StartedAfter.AddSeconds(-2)
            } |
            Sort-Object StartTime -Descending)
        $visible = $candidates |
            Where-Object { $_.MainWindowHandle -ne 0 } |
            Select-Object -First 1
        if ($null -ne $visible) {
            return $visible
        }
        if ($candidates.Count -gt 0) {
            $fallback = $candidates[0]
        }
        Start-Sleep -Milliseconds 250
    }
    if ($null -ne $fallback) {
        return $fallback
    }
    throw 'Notepad did not remain running after launch'
}

function Test-ProcessAlive([System.Diagnostics.Process]$Process) {
    try {
        $Process.Refresh()
        return -not $Process.HasExited
    }
    catch {
        return $false
    }
}

function Get-ProcessSample([System.Diagnostics.Process]$Process, [string]$Label) {
    $timestamp = [DateTime]::UtcNow.ToString('o')
    if (-not (Test-ProcessAlive $Process)) {
        return [ordered]@{
            timestamp_utc = $timestamp
            label = $Label
            pid = $Process.Id
            alive = $false
            working_set_bytes = $null
            private_memory_bytes = $null
            handle_count = $null
            thread_count = $null
        }
    }
    $Process.Refresh()
    return [ordered]@{
        timestamp_utc = $timestamp
        label = $Label
        pid = $Process.Id
        alive = $true
        working_set_bytes = $Process.WorkingSet64
        private_memory_bytes = $Process.PrivateMemorySize64
        handle_count = $Process.HandleCount
        thread_count = $Process.Threads.Count
    }
}

function Test-DllUnlocked([string]$Path) {
    try {
        $stream = [IO.File]::Open(
            $Path,
            [IO.FileMode]::Open,
            [IO.FileAccess]::Read,
            [IO.FileShare]::None
        )
        $stream.Dispose()
        return $true
    }
    catch {
        return $false
    }
}

function Get-DiagnosticWriterIdentity([int]$ProcessId) {
    $process = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if ($null -eq $process) {
        return [ordered]@{ pid = $ProcessId; alive = $false }
    }
    $path = $null
    $fileVersion = $null
    $productVersion = $null
    try {
        $path = [string]$process.Path
        $item = Get-Item -LiteralPath $path
        $fileVersion = [string]$item.VersionInfo.FileVersion
        $productVersion = [string]$item.VersionInfo.ProductVersion
    }
    catch {
        # PID and process name remain useful when package/security boundaries hide the image path.
    }
    return [ordered]@{
        pid = $ProcessId
        alive = $true
        process_name = [string]$process.ProcessName
        executable = $path
        file_version = $fileVersion
        product_version = $productVersion
        session_id = $process.SessionId
    }
}

function Get-DiagnosticSnapshot([string]$Label) {
    if ($null -eq $diagnosticMapping) {
        return $null
    }
    $words = $diagnosticMapping.ReadStable()
    if ($null -eq $words -or
        $words[0] -ne 0x4D494E43 -or
        $words[1] -notin @(1, 2, 3)) {
        return $null
    }
    return [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        label = $Label
        sequence = $words[2]
        schema_version = $words[1]
        pid = $words[3]
        active_objects = $words[4]
        server_locks = $words[5]
        key_sinks = $words[6]
        thread_sinks = $words[7]
        context_sinks = $words[8]
        compositions = $words[9]
        active_services = $words[10]
        can_unload = ($words[11] -eq 1)
        candidate_ui_elements = $words[13]
        candidate_windows = $words[14]
        pointer_captures = $words[15]
    }
}

function Add-DiagnosticSample([string]$Label) {
    $snapshot = Get-DiagnosticSnapshot $Label
    if ($null -ne $snapshot) {
        if ($null -eq $script:diagnosticWriterPid) {
            $initialHostPid = $hostProcess.Id
            $script:diagnosticWriterPid = [int]$snapshot.pid
            $script:diagnosticWriterIdentity = Get-DiagnosticWriterIdentity $script:diagnosticWriterPid
            $matchesInitialHost = $script:diagnosticWriterPid -eq $initialHostPid
            if ($matchesInitialHost) {
                $script:hostBinding = 'matched_launch_process'
            }
            else {
                $writerProcess = Get-Process -Id $script:diagnosticWriterPid -ErrorAction SilentlyContinue
                $validWriter = $null -ne $writerProcess -and
                    [string]$writerProcess.ProcessName -ieq 'Notepad' -and
                    $writerProcess.SessionId -eq $hostProcess.SessionId
                if ($validWriter) {
                    $script:hostProcessReboundFromPid = $initialHostPid
                    $script:hostProcess = $writerProcess
                    $script:hostBinding = 'rebound_to_diagnostic_writer'
                    if ($null -eq $script:environmentRecord.host_process_initial) {
                        $script:environmentRecord.host_process_initial =
                            $script:environmentRecord.host_process
                    }
                    $script:environmentRecord.host_process = [ordered]@{
                        pid = $script:diagnosticWriterIdentity.pid
                        executable = $script:diagnosticWriterIdentity.executable
                        file_version = $script:diagnosticWriterIdentity.file_version
                        product_version = $script:diagnosticWriterIdentity.product_version
                        identity_source = 'diagnostic_writer'
                    }
                    Write-JsonAtomically (Join-Path $runDirectory 'environment.json') $environmentRecord
                }
                else {
                    $script:hostBinding = 'diagnostic_writer_rejected'
                }
            }
            $diagnosticMapping.SetTargetProcessId($script:diagnosticWriterPid)
            Write-Event 'DiagnosticWriterBound' ([ordered]@{
                writer_pid = $script:diagnosticWriterPid
                initial_host_pid = $initialHostPid
                matches_initial_host_pid = $matchesInitialHost
                host_binding = $script:hostBinding
                writer = $script:diagnosticWriterIdentity
            })
        }
        elseif ($snapshot.pid -ne $script:diagnosticWriterPid) {
            return $null
        }
        $diagnosticSamples.Add($snapshot)
        Write-Event 'InternalCountersObserved' ([ordered]@{
            label = $Label
            sequence = $snapshot.sequence
            writer_pid = $snapshot.pid
            active_objects = $snapshot.active_objects
            server_locks = $snapshot.server_locks
            key_sinks = $snapshot.key_sinks
            thread_sinks = $snapshot.thread_sinks
            context_sinks = $snapshot.context_sinks
            compositions = $snapshot.compositions
            active_services = $snapshot.active_services
            candidate_ui_elements = $snapshot.candidate_ui_elements
            candidate_windows = $snapshot.candidate_windows
            pointer_captures = $snapshot.pointer_captures
            can_unload = $snapshot.can_unload
        })
    }
    return $snapshot
}

function Read-CaseResult {
    while ($true) {
        $answer = (Read-Host '结果：Y=通过  N=失败  S=跳过  Q=结束本次采集').Trim().ToUpperInvariant()
        switch ($answer) {
            'Y' { return 'passed' }
            'N' { return 'failed' }
            'S' { return 'skipped' }
            'Q' { return 'aborted' }
            default { Write-Host '请输入 Y、N、S 或 Q。' -ForegroundColor Yellow }
        }
    }
}

function Read-FocusOutcome {
    while ($true) {
        Write-Host '观察结果：C=取消  R=仍在原 Notepad  P=提交在原 Notepad  X=其他/异常'
        $answer = (Read-Host '选择 C/R/P/X').Trim().ToUpperInvariant()
        switch ($answer) {
            'C' { return 'cancelled_in_original_context' }
            'R' { return 'remained_in_original_context' }
            'P' { return 'committed_in_original_context' }
            'X' { return 'other_or_abnormal' }
            default { Write-Host '请输入 C、R、P 或 X。' -ForegroundColor Yellow }
        }
    }
}

if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = $defaultOutputRoot
}
$OutputRoot = Assert-OutputRoot $OutputRoot
$installed = Get-InstalledState
$hostInfo = Get-HostExecutable $HostName
$environment = Get-WindowsEnvironment
$displayJson = & $displayProbeScript
if ($LASTEXITCODE -ne 0) {
    throw "Display environment probe failed with exit code $LASTEXITCODE"
}
$displayEnvironment = ($displayJson -join [Environment]::NewLine) | ConvertFrom-Json

if ($ValidateOnly) {
    [ordered]@{
        validation = 'passed'
        host = $hostInfo
        registration_complete = [bool]$installed.registration.complete
        registered_dll = $installed.dll
        dll_sha256 = $installed.dll_sha256
        installed_lexicon = $installed.lexicon
        lexicon_sha256 = $installed.lexicon_sha256
        output_root = $OutputRoot
        case_set = $CaseSet
        displays = $displayEnvironment
        launches_gui = $false
        captures_input_text = $false
    } | ConvertTo-Json -Depth 6
    exit 0
}

$existingNotepad = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue)
if ($existingNotepad.Count -gt 0) {
    Write-Host '为避免碰到未保存的用户标签页，请先关闭所有现有 Notepad 窗口。' -ForegroundColor Yellow
    [void](Read-Host '关闭完成后按 Enter 继续')
    $existingNotepad = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue)
    if ($existingNotepad.Count -gt 0) {
        throw 'Existing Notepad processes remain; collector stopped without launching a test host'
    }
}

$runId = "{0}-notepad-{1}" -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $CaseSet.ToLowerInvariant()
$runDirectory = Join-Path $OutputRoot $runId
if (Test-Path -LiteralPath $runDirectory) {
    throw "Run directory already exists: $runDirectory"
}
New-Item -ItemType Directory -Path $runDirectory | Out-Null

$eventsPath = Join-Path $runDirectory 'events.jsonl'
$cases = [System.Collections.Generic.List[object]]::new()
$samples = [System.Collections.Generic.List[object]]::new()
$diagnosticSamples = [System.Collections.Generic.List[object]]::new()
$runStatus = 'running'
$focusOutcome = 'not_observed'
$hostProcess = $null
$hostProcessInitialId = $null
$hostProcessReboundFromPid = $null
$hostBinding = 'unbound'
$diagnosticMapping = $null
$diagnosticWriterPid = $null
$diagnosticWriterIdentity = $null
$diagnosticFinalZero = $false
$lastDiagnosticSample = $null
$maxDisplayRefreshRate = @(
    $displayEnvironment.monitors |
        ForEach-Object {
            if ($null -ne $_.refresh_rate_hz -and [int]$_.refresh_rate_hz -gt 0) {
                [int]$_.refresh_rate_hz
            }
        }
) | Measure-Object -Maximum | Select-Object -ExpandProperty Maximum
if ($null -eq $maxDisplayRefreshRate) {
    $maxDisplayRefreshRate = 60
}
# One layout edit session publishes four diagnostic sequence transitions. Allow six seconds at
# the fastest active display rate, while retaining the original 1200 floor for 60 Hz hosts.
$m02LayoutSequenceDeltaLimit = [Math]::Max(1200, [int]$maxDisplayRefreshRate * 24)

function Write-Event([string]$EventName, [object]$Data) {
    $eventValue = [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        event = $EventName
        host = $HostName
        host_pid = if ($null -eq $hostProcess) { $null } else { $hostProcess.Id }
        data = $Data
        text_captured = $false
    }
    ($eventValue | ConvertTo-Json -Compress -Depth 8) |
        Add-Content -LiteralPath $eventsPath -Encoding utf8
}

function Add-Case([string]$Id, [string]$Result, [string]$Evidence) {
    $cases.Add([ordered]@{
        case_id = $Id
        result = $Result
        evidence = $Evidence
    })
    Write-Event 'CaseRecorded' ([ordered]@{ case_id = $Id; result = $Result })
}

function Add-Sample([string]$Label) {
    if ($null -ne $hostProcess) {
        $samples.Add((Get-ProcessSample $hostProcess $Label))
        $script:lastDiagnosticSample = Add-DiagnosticSample $Label
    }
}

$environmentRecord = [ordered]@{
    run_id = $runId
    run_kind = 'interactive_notepad_p0_smoke'
    case_set = $CaseSet
    started_utc = [DateTime]::UtcNow.ToString('o')
    timezone = [TimeZoneInfo]::Local.Id
    windows_kernel = $environment.windows_kernel
    windows_display_version = $environment.windows_display_version
    cpu = $environment.cpu
    logical_processors = $environment.logical_processors
    memory_bytes = $environment.memory_bytes
    rustc = $environment.rustc
    cargo = $environment.cargo
    target = $environment.target
    windows_sdk = $environment.windows_sdk
    windows_crate = $environment.windows_crate
    host_launcher = $hostInfo
    displays = $displayEnvironment
    host_process = $null
    host_process_initial = $null
    input_text_capture = 'disabled'
}
Write-JsonAtomically (Join-Path $runDirectory 'environment.json') $environmentRecord

Write-JsonAtomically (Join-Path $runDirectory 'build-manifest.json') ([ordered]@{
    run_id = $runId
    installed_dll = $installed.dll
    dll_sha256 = $installed.dll_sha256
    installed_tool = $installed.tool
    tool_sha256 = $installed.tool_sha256
    installed_lexicon = $installed.lexicon
    lexicon_sha256 = $installed.lexicon_sha256
    installed_lexicon_manifest = $installed.lexicon_manifest
    lexicon_manifest_sha256 = $installed.lexicon_manifest_sha256
    deployment_payload_id = [string]$installed.deploy.payload_id
    installed_self_check = 'passed'
    target = 'x86_64-pc-windows-msvc'
    signature = 'not_verified'
})

Write-JsonAtomically (Join-Path $runDirectory 'registration.json') ([ordered]@{
    run_id = $runId
    observed_utc = [DateTime]::UtcNow.ToString('o')
    com = [bool]$installed.registration.com
    path = [string]$installed.registration.path
    profile = [bool]$installed.registration.profile
    profile_default_enabled = [bool]$installed.registration.profile_default_enabled
    profile_enabled = [bool]$installed.registration.profile_enabled
    category_keyboard = [bool]$installed.registration.category_keyboard
    category_display_attribute = [bool]$installed.registration.category_display_attribute
    category_ui_element = [bool]$installed.registration.category_ui_element
    category_immersive = [bool]$installed.registration.category_immersive
    user_language_tag = [string]$installed.user_language.language_tag
    user_language_tip_id = [string]$installed.user_language.tip_id
    user_language_tip_present = [bool]$installed.user_language.tip_present
    user_language_tip_occurrences = [int]$installed.user_language.tip_occurrences
    complete = [bool]$installed.registration.complete
    system_default_input_method = 'not_changed_by_collector'
})

Write-JsonAtomically (Join-Path $runDirectory 'uninstall.json') ([ordered]@{
    run_id = $runId
    status = 'not_run'
    reason = 'Host smoke does not unregister or remove the active development installation.'
})

Write-Event 'CollectorStarted' ([ordered]@{
    run_id = $runId
    registration_complete = [bool]$installed.registration.complete
    dll_hash = $installed.dll_sha256
})

try {
    $testDocument = Join-Path $runDirectory 'notepad-smoke.txt'
    [IO.File]::WriteAllBytes($testDocument, [byte[]]@())
    $diagnosticMapping = [CnimeM01DiagnosticMapping]::Create([string]$hostInfo.package_family_name)
    $existingIds = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
    $launchTime = [DateTime]::UtcNow
    $startedProcess = Start-Process -FilePath $hostInfo.launcher_executable -ArgumentList @($testDocument) -PassThru
    $hostProcess = Wait-ForNotepadProcess $startedProcess $existingIds $launchTime
    $hostProcessInitialId = $hostProcess.Id
    $hostBinding = 'launch_process'
    $diagnosticMapping.SetTargetProcessId($hostProcess.Id)
    $actualExecutable = $null
    $actualFileVersion = $null
    $actualProductVersion = $null
    try {
        $actualExecutable = [string]$hostProcess.Path
        $actualItem = Get-Item -LiteralPath $actualExecutable
        $actualFileVersion = [string]$actualItem.VersionInfo.FileVersion
        $actualProductVersion = [string]$actualItem.VersionInfo.ProductVersion
    }
    catch {
        # Package metadata and launcher version remain available when process path is restricted.
    }
    $environmentRecord.host_process = [ordered]@{
        pid = $hostProcess.Id
        executable = $actualExecutable
        file_version = $actualFileVersion
        product_version = $actualProductVersion
        identity_source = 'launch_discovery'
    }
    Write-JsonAtomically (Join-Path $runDirectory 'environment.json') $environmentRecord
    Write-Event 'HostStarted' ([ordered]@{
        launcher_executable = $hostInfo.launcher_executable
        launcher_file_version = $hostInfo.launcher_file_version
        package_version = $hostInfo.package_version
        process_executable = $actualExecutable
        process_file_version = $actualFileVersion
        controlled_document = 'notepad-smoke.txt'
    })
    Add-Sample 'host_started'

    Write-Host ''
    $collectorTitle = switch ($CaseSet) {
        'M02Mouse' { 'CNIME M0.2d - Notepad 鼠标短冒烟' }
        'M02Display' { 'CNIME M0.2d - Notepad 布局/双屏短冒烟' }
        'M02Pacing' { 'CNIME M0.2d - Notepad 60/144Hz 跟随节奏短冒烟' }
        'M04Lexicon' { '当码农想要个输入法 M0.4 - Notepad 系统词库短冒烟' }
        'M04CandidateRegression' { '当码农想要个输入法 M0.4 - 候选结构与无闪烁回归' }
        default { 'CNIME M0.1 - Notepad P0 首轮验收' }
    }
    Write-Host $collectorTitle -ForegroundColor Cyan
    Write-Host "证据目录：$runDirectory"
    Write-Host '采集器不会读取剪贴板、Notepad 文本或按键内容，只记录通过/失败和资源计数。'
    Write-Host '请在新打开的空白 Notepad 中测试；每项完成后回到本窗口输入结果。'
    $refreshSummary = @(
        $displayEnvironment.monitors |
            ForEach-Object { "$($_.device)=$($_.refresh_rate_hz)Hz" }
    ) -join ', '
    Write-Host "显示环境：$($displayEnvironment.monitor_count) 屏，$($displayEnvironment.scale_scope)，$refreshSummary。"
    Write-Host ''

    if ($CaseSet -in @('M02Mouse', 'M02Display', 'M02Pacing', 'M04Lexicon', 'M04CandidateRegression')) {
        $diagnosticCaseId = if ($isM04CaseSet) { 'M04-DIAG-BIND' } else { 'M02-DIAG-BIND' }
        Write-Host "$diagnosticCaseId - 绑定当前测试窗口的 TIP 诊断" -ForegroundColor Green
        Write-Host '1. 在新打开的 Notepad 中，用 Win+Space 切换离开 CNIME。'
        Write-Host '2. 再用 Win+Space 切回 CNIME M0.1。'
        [void](Read-Host '切回完成后按 Enter，采集器将绑定实际承载这个标签页的 Notepad 进程')
        Start-Sleep -Milliseconds 500
        Add-Sample 'after_activation_preflight'
        if ($diagnosticSamples.Count -eq 0) {
            Write-Warning '尚未观察到诊断映射；请确认已在测试 Notepad 中切回 CNIME，再重试一次。'
            [void](Read-Host '再次切走并切回 CNIME 后按 Enter')
            Start-Sleep -Milliseconds 500
            Add-Sample 'after_activation_preflight_retry'
        }
        $diagnosticBound = $diagnosticSamples.Count -gt 0 -and
            $hostBinding -in @('matched_launch_process', 'rebound_to_diagnostic_writer')
        if ($diagnosticBound) {
            Add-Case $diagnosticCaseId 'passed' 'schema-v2 mapping observed and bound to a live Notepad process in the current session'
        }
        else {
            Add-Case $diagnosticCaseId 'failed' 'schema-v2 mapping was absent or its publisher could not be bound to the controlled Notepad session'
            $runStatus = 'diagnostics_unavailable'
        }
    }

    $caseDefinitions = @(
        [ordered]@{
            id = 'M01-ACT-001'
            title = '激活和停用 smoke'
            instructions = @(
                '1. 在 Notepad 中按 Win+Space，选择 CNIME M0.1。',
                '2. 再切换到系统输入法，然后切回 CNIME M0.1。',
                '3. 验证 Notepad 没有崩溃、卡死或失去输入。'
            )
            evidence = 'manual activation/deactivation observation; no internal sink trace'
        },
        [ordered]@{
            id = 'M01-COMP-001'
            title = 'nihao 单次提交'
            instructions = @(
                '1. 清空测试文档。',
                '2. 输入 nihao，不要手工选字。',
                '3. 按 Space，必须只出现一个“你好”，不能残留 nihao。'
            )
            evidence = 'controlled fixture manual observation'
        },
        [ordered]@{
            id = 'M01-COMP-002'
            title = 'zhongwen 单次提交'
            instructions = @(
                '1. 清空测试文档。',
                '2. 输入 zhongwen 后按 Space。',
                '3. 必须只出现一个“中文”，不能重复提交。'
            )
            evidence = 'controlled fixture manual observation'
        },
        [ordered]@{
            id = 'M01-COMP-006'
            title = '提交后 caret 位于末端'
            instructions = @(
                '1. 清空测试文档，输入 nihao 后按 Space。',
                '2. 不移动光标，继续输入 x 后按 Enter。',
                '3. 最终顺序必须是“你好x”，不能是“x你好”或插入在两个汉字中间。'
            )
            evidence = 'controlled post-commit caret observation'
        },
        [ordered]@{
            id = 'M01-COMP-003'
            title = 'Backspace 回删到空'
            instructions = @(
                '1. 清空测试文档并输入 nihao，不按 Space。',
                '2. 连续按 Backspace 五次。',
                '3. preedit 必须消失，文档中不能产生提交文本。'
            )
            evidence = 'controlled fixture manual observation'
        },
        [ordered]@{
            id = 'M01-COMP-004'
            title = 'Escape 取消'
            instructions = @(
                '1. 清空测试文档并输入 nihao，不按 Space。',
                '2. 按 Escape。',
                '3. preedit 必须消失，文档中保持为空。'
            )
            evidence = 'controlled fixture manual observation'
        },
        [ordered]@{
            id = 'M01-COMP-005'
            title = '未命中 Enter 原样提交'
            instructions = @(
                '1. 清空测试文档并输入 abc。',
                '2. 按 Enter。',
                '3. 必须恰好出现一次 abc。'
            )
            evidence = 'controlled fixture manual observation'
        },
        [ordered]@{
            id = 'M01-KEY-001'
            title = '应用快捷键放行'
            instructions = @(
                '1. 清空测试文档，再输入 abc 后按 Enter。',
                '2. 按 Ctrl+A，Notepad 必须选中整个 abc。',
                '3. 按 Delete，文档应恢复为空。'
            )
            evidence = 'manual Notepad shortcut observation'
        },
        [ordered]@{
            id = 'M01-UNDO-001'
            title = 'composition 原子撤销'
            instructions = @(
                '1. 清空测试文档，输入 abc 后按 Enter。',
                '2. 只按一次 Ctrl+Z。',
                '3. 整个 abc 必须一次消失，不能留下 a、ab 或其他部分文本。'
            )
            evidence = 'controlled composition undo observation'
        }
    )

    if ($CaseSet -eq 'M02Mouse') {
        $caseDefinitions = @(
            [ordered]@{
                id = 'M02-MOUSE-COMMIT'
                title = '点击第二候选只提交一次'
                instructions = @(
                    '1. 清空测试文档，输入 nihao，不按 Space。',
                    '2. 用鼠标点击第二项“你号”。',
                    '3. 必须只提交一个“你号”，候选窗消失，Notepad 仍保持输入焦点。'
                )
                evidence = 'manual pointer commit plus schema v2 lifecycle counters'
            },
            [ordered]@{
                id = 'M02-MOUSE-DRAGOUT'
                title = '按下后拖出释放零提交'
                instructions = @(
                    '1. 清空测试文档，输入 nihao，不按 Space。',
                    '2. 在第三项“泥豪”上按住鼠标，保持第三行高度，水平拖到候选窗左侧或右侧外再释放。',
                    '3. 不得提交“泥豪”或任何候选；随后按 Escape，preedit 和候选窗必须一起消失。'
                )
                evidence = 'manual capture-loss/cancel observation plus schema v2 pointer counter'
            },
            [ordered]@{
                id = 'M02-MOUSE-UNDO'
                title = '鼠标提交保持原子撤销'
                instructions = @(
                    '1. 清空测试文档，输入 nihao，鼠标点击第二项“你号”。',
                    '2. 只按一次 Ctrl+Z。',
                    '3. 整个“你号”必须一次消失，不能留下单字、原始 nihao 或候选窗。'
                )
                evidence = 'manual pointer commit undo observation'
            }
        )
    }
    elseif ($CaseSet -eq 'M02Display') {
        $caseDefinitions = @(
            [ordered]@{
                id = 'M02-LAYOUT-CROSS'
                title = 'composition 期间跨屏跟随'
                instructions = @(
                    '1. 清空测试文档，把普通大小的 Notepad 放在一个显示器中，输入 nihao，不按 Space。',
                    '2. 候选窗可见时按 Win+Shift+左方向键或右方向键，把整个 Notepad 移到另一显示器。',
                    '3. 候选窗必须跟到新 caret，旧位置不能残留窗口，也不能抢焦点；随后点击第二项，只提交一次“你号”。'
                )
                evidence = 'manual cross-monitor host-location refresh plus commit observation'
            },
            [ordered]@{
                id = 'M02-LAYOUT-RESIZE'
                title = '最大化/还原时跟随且无幽灵窗'
                instructions = @(
                    '1. 清空测试文档，输入 nihao，不按 Space。',
                    '2. 候选窗可见时点击 Notepad 最大化按钮，再点击还原按钮。',
                    '3. 每次布局变化后候选窗都必须只在当前 caret 附近出现一个；不得留在旧位置、跳到(0,0)或夺取输入焦点；最后按 Escape，preedit 和候选窗一起消失。'
                )
                evidence = 'manual resize layout notification and zero-commit cleanup observation'
            },
            [ordered]@{
                id = 'M02-LAYOUT-EDGE'
                title = '工作区边缘翻转和约束'
                instructions = @(
                    '1. 清空文档，把 Notepad 调成较矮的普通窗口并移到任一显示器底部。',
                    '2. 连续按 Enter，直到 caret 位于编辑区最后一个可见行、距该显示器工作区底边不足一个候选窗高度；再输入 nihao。',
                    '3. 候选窗必须完整留在该显示器工作区内并翻到 caret 上方；候选可见时轻微移动 Notepad，窗口必须继续跟随且无旧位置残影。',
                    '4. 最后按 Escape，preedit 和候选窗一起消失，不能提交任何候选。'
                )
                evidence = 'manual work-area flip clamp and moving-layout observation'
            }
        )
    }
    elseif ($CaseSet -eq 'M02Pacing') {
        $caseDefinitions = @(
            [ordered]@{
                id = 'M02-LAYOUT-PACING'
                title = '60/144Hz 双屏连续拖动跟随'
                instructions = @(
                    '1. 清空文档，把 Notepad 放到主屏（本轮探测为 144Hz），输入 nihao，不按 Space。',
                    '2. 候选可见时连续、平缓地拖动 Notepad 约 3 秒；候选必须贴着 caret 流畅跟随，不得呈现明显 30fps 阶梯跳动、拖尾、幽灵窗或抢焦点。',
                    '3. 用 Win+Shift+方向键移到另一块屏（本轮探测为 60Hz），再连续、平缓地拖动约 3 秒；候选仍应按该屏节奏稳定跟随。',
                    '4. 按 Escape；preedit 和候选窗一起消失，不能提交任何候选。'
                )
                evidence = 'manual 60/144Hz continuous-drag observation plus refresh-rate-scaled diagnostic sequence gate'
            }
        )
    }
    elseif ($isM04CaseSet) {
        $caseDefinitions = @(
            [ordered]@{
                id = 'M04-LEXICON-001'
                title = '真实整词、单字回退与无闪烁刷新'
                instructions = @(
                    '1. 清空测试文档，稍慢地逐字母输入 shurufa，不按 Space。',
                    '2. 候选窗首次出现后必须原位连续刷新，不能随每个字母闪烁、消失重现或跳焦点。',
                    '3. 完整词只能出现真实词条“输入法”，随后是单字“输、书、数”等；不能出现“输入发、书如发、数如发”等任意拼接词。',
                    '4. 按 Space；必须只提交一次“输入法”，候选窗随即消失。'
                )
                evidence = 'manual product candidate-shape and persistent-window refresh observation'
            },
            [ordered]@{
                id = 'M04-LEXICON-002'
                title = '方向键逐音节选择并原子提交'
                instructions = @(
                    '1. 清空测试文档，输入 xianjin。',
                    '2. 列表前部必须包含“现金、先进、现今、陷进、献金”，随后数字 6 对应单字“先”。',
                    '3. 按数字 6；composition 必须变为“先jin”，候选窗继续显示，不能提前提交。',
                    '4. 再按 Space；必须只提交一次“先进”。只按一次 Ctrl+Z，整个“先进”必须一次消失。'
                )
                evidence = 'manual syllable consumption, live composition and atomic undo observation'
            },
            [ordered]@{
                id = 'M04-LEXICON-003'
                title = '数字键选择多整词候选'
                instructions = @(
                    '1. 清空测试文档，输入 xianjin。',
                    '2. 数字 2 必须对应完整词“先进”，数字序号和高亮文本一致。',
                    '3. 按数字 2；必须只提交一次“先进”，不能留下拼音或再次弹出候选。',
                    '4. 只按一次 Ctrl+Z；整个“先进”必须一次消失。'
                )
                evidence = 'manual stable candidate snapshot and staged digit selection observation'
            },
            [ordered]@{
                id = 'M04-DECODE-001'
                title = '有界整句解码'
                instructions = @(
                    '1. 清空测试文档，输入 bendimoxing。',
                    '2. 首项必须是“本地模型”。',
                    '3. 按 Space；必须只提交一次完整“本地模型”。'
                )
                evidence = 'manual bounded multi-entry decode observation'
            },
            [ordered]@{
                id = 'M04-MOUSE-001'
                title = '鼠标逐字选择与原子撤销'
                instructions = @(
                    '1. 清空测试文档，输入 xianjin，用鼠标点击完整词之后的单字“先”（当前为第 6 项）。',
                    '2. composition 必须变为“先jin”，候选窗继续显示，Notepad 仍有焦点。',
                    '3. 按 Space 提交首项“进”，最终文本必须是“先进”。',
                    '4. 只按一次 Ctrl+Z；整个“先进”必须一次消失。'
                )
                evidence = 'manual partial pointer selection, focus preservation and atomic undo observation'
            },
            [ordered]@{
                id = 'M04-CANCEL-001'
                title = 'Escape 与 Backspace 取消'
                instructions = @(
                    '1. 清空测试文档，输入 shurufa 后按 Escape；拼音和候选窗必须一起消失。',
                    '2. 再输入 nihao，连续按 Backspace 五次；拼音和候选窗必须一起消失。',
                    '3. 文档必须仍为空，不能误提交候选。'
                )
                evidence = 'manual composition and candidate cleanup observation'
            },
            [ordered]@{
                id = 'M04-RAW-001'
                title = '未知拼音 Enter 原样提交'
                instructions = @(
                    '1. 清空测试文档，输入 abc。',
                    '2. 按 Enter；必须恰好提交一次 abc，不能崩溃、卡住或转成伪中文。',
                    '3. 只按一次 Ctrl+Z；整个 abc 必须一次消失。'
                )
                evidence = 'manual unknown-input degradation and atomic undo observation'
            }
        )
        if ($CaseSet -eq 'M04CandidateRegression') {
            $caseDefinitions = @(
                $caseDefinitions |
                    Where-Object { $_.id -in @('M04-LEXICON-001', 'M04-LEXICON-002') }
            )
        }
    }
    elseif ($CaseSet -eq 'CaretUndo') {
        $regressionIds = @('M01-COMP-001', 'M01-COMP-005', 'M01-COMP-006', 'M01-UNDO-001')
        $caseDefinitions = @($caseDefinitions | Where-Object id -in $regressionIds)
    }
    elseif ($CaseSet -eq 'Lifecycle') {
        $lifecycleIds = @('M01-ACT-001', 'M01-COMP-001')
        $caseDefinitions = @($caseDefinitions | Where-Object id -in $lifecycleIds)
    }

    foreach ($case in $caseDefinitions) {
        if (-not (Test-ProcessAlive $hostProcess)) {
            Add-Case $case.id 'not_run' 'controlled Notepad process exited before this case'
            $runStatus = 'host_exited_early'
            break
        }
        Write-Host ''
        Write-Host "$($case.id) - $($case.title)" -ForegroundColor Green
        foreach ($instruction in $case.instructions) {
            Write-Host $instruction
        }
        $sequenceBefore = if ($null -eq $script:lastDiagnosticSample) {
            $null
        } else {
            [long]$script:lastDiagnosticSample.sequence
        }
        $result = Read-CaseResult
        Add-Sample "after_$($case.id)"
        $evidence = $case.evidence
        if ($CaseSet -in @('M02Display', 'M02Pacing') -and
            $null -ne $sequenceBefore -and
            $null -ne $script:lastDiagnosticSample) {
            $sequenceDelta = [long]$script:lastDiagnosticSample.sequence - $sequenceBefore
            $evidence = "$evidence; diagnostic sequence delta=$sequenceDelta (limit=$m02LayoutSequenceDeltaLimit)"
            Write-Event 'LayoutRefreshRateObserved' ([ordered]@{
                case_id = $case.id
                sequence_delta = $sequenceDelta
                limit = $m02LayoutSequenceDeltaLimit
            })
            if ($sequenceDelta -gt $m02LayoutSequenceDeltaLimit -and $result -eq 'passed') {
                $result = 'failed'
                Write-Warning "$($case.id) 触发过量布局刷新：$sequenceDelta > $m02LayoutSequenceDeltaLimit，自动改判失败。"
            }
        }
        Add-Case $case.id $result $evidence
        if ($result -eq 'aborted') {
            $runStatus = 'aborted_by_operator'
            break
        }
    }

    if ($CaseSet -eq 'Full' -and $runStatus -eq 'running' -and (Test-ProcessAlive $hostProcess)) {
        Write-Host ''
        Write-Host 'M01-FOCUS-001-SMOKE - 单次焦点/context 观察' -ForegroundColor Green
        Write-Host '1. 清空 Notepad，输入 nihao，但不要按 Space。'
        Write-Host '2. Alt+Tab 切到本 PowerShell 窗口，再切回 Notepad。'
        Write-Host '3. 只观察 composition 是取消、仍留在原 Notepad、还是提交在原 Notepad。'
        Write-Host '4. 若文字出现在其他应用、重复出现或 Notepad 崩溃，选择失败。'
        $focusResult = Read-CaseResult
        if ($focusResult -eq 'passed') {
            $focusOutcome = Read-FocusOutcome
            if ($focusOutcome -eq 'other_or_abnormal') {
                $focusResult = 'failed'
            }
        }
        Add-Case 'M01-FOCUS-001-SMOKE' $focusResult 'one focus transition only; formal 100-cycle case remains open'
        Write-Event 'FocusOutcomeObserved' ([ordered]@{ outcome = $focusOutcome; result = $focusResult })
        Add-Sample 'after_M01-FOCUS-001-SMOKE'
        if ($focusResult -eq 'aborted') {
            $runStatus = 'aborted_by_operator'
        }
    }

    if ($runStatus -eq 'running') {
        $runStatus = if (($cases | Where-Object result -eq 'failed').Count -gt 0) {
            'completed_with_failures'
        }
        else {
            'completed_manual_smoke'
        }
    }

    Write-Host ''
    Write-Host '收口步骤' -ForegroundColor Cyan
    Write-Host '1. 在 Notepad 中用 Win+Space 切换离开 CNIME M0.1。'
    [void](Read-Host '切换完成后先不要关闭 Notepad，按 Enter 采集停用后的内部计数')
    Start-Sleep -Milliseconds 500
    Add-Sample 'after_deactivate'
    Write-Host '2. 关闭这次由采集器打开的 Notepad 窗口；测试文件不需要保存。'
    [void](Read-Host '关闭完成后按 Enter，采集器将检查进程退出、DLL 文件锁和最终计数')

    $exitDeadline = [DateTime]::UtcNow.AddSeconds(15)
    while ((Test-ProcessAlive $hostProcess) -and [DateTime]::UtcNow -lt $exitDeadline) {
        Start-Sleep -Milliseconds 250
    }
    Add-Sample 'after_close_request'
    $hostExited = -not (Test-ProcessAlive $hostProcess)
    $dllUnlocked = Test-DllUnlocked $installed.dll
    $lexiconUnlocked = Test-DllUnlocked $installed.lexicon
    $deactivateSnapshot = @($diagnosticSamples | Where-Object label -eq 'after_deactivate') |
        Select-Object -Last 1
    $finalSnapshot = @($diagnosticSamples | Where-Object label -eq 'after_close_request') |
        Select-Object -Last 1
    $deactivateClean = $null -ne $deactivateSnapshot -and
        $deactivateSnapshot.server_locks -eq 0 -and
        $deactivateSnapshot.key_sinks -eq 0 -and
        $deactivateSnapshot.thread_sinks -eq 0 -and
        $deactivateSnapshot.context_sinks -eq 0 -and
        $deactivateSnapshot.compositions -eq 0 -and
        $deactivateSnapshot.active_services -eq 0 -and
        $deactivateSnapshot.candidate_ui_elements -eq 0 -and
        $deactivateSnapshot.candidate_windows -eq 0 -and
        $deactivateSnapshot.pointer_captures -eq 0
    $diagnosticFinalZero = $null -ne $finalSnapshot -and
        $finalSnapshot.active_objects -eq 0 -and
        $finalSnapshot.server_locks -eq 0 -and
        $finalSnapshot.key_sinks -eq 0 -and
        $finalSnapshot.thread_sinks -eq 0 -and
        $finalSnapshot.context_sinks -eq 0 -and
        $finalSnapshot.compositions -eq 0 -and
        $finalSnapshot.active_services -eq 0 -and
        $finalSnapshot.candidate_ui_elements -eq 0 -and
        $finalSnapshot.candidate_windows -eq 0 -and
        $finalSnapshot.pointer_captures -eq 0 -and
        $finalSnapshot.can_unload
    # A restrictive lexicon handle can legitimately belong to another active
    # application using CNIME (including this interactive collector's terminal).
    # It is a global observation and cannot be attributed to the target host.
    $unloadResult = if (-not $hostExited -or -not $dllUnlocked) {
        'failed'
    }
    elseif ($deactivateClean -and $diagnosticFinalZero) {
        'passed'
    }
    else {
        'partial'
    }
    $unloadCaseId = if ($isM04CaseSet) {
        'M04-UNLOAD-001'
    } elseif ($CaseSet -in @('M02Mouse', 'M02Display', 'M02Pacing')) {
        'M02-UNLOAD-001'
    } else {
        'M01-UNLOAD-001'
    }
    $unloadEvidence = if ($isM04CaseSet) {
        "target process exit, DLL unlock, target text-free counters; global lexicon unlocked=$lexiconUnlocked (observation only)"
    } else {
        'process exit, DLL lock, and collector-owned text-free internal counter snapshot'
    }
    Add-Case $unloadCaseId $unloadResult $unloadEvidence
    Write-Event 'HostCloseObserved' ([ordered]@{
        process_exited = $hostExited
        installed_dll_unlocked = $dllUnlocked
        installed_lexicon_unlocked = $lexiconUnlocked
        deactivate_counters_clean = $deactivateClean
        final_counters_zero = $diagnosticFinalZero
    })
}
catch {
    $runStatus = 'collector_error'
    Write-Event 'CollectorError' ([ordered]@{
        category = $_.Exception.GetType().Name
        message = $_.Exception.Message
    })
    Write-Warning $_.Exception.Message
}
finally {
    $caseLines = [System.Collections.Generic.List[string]]::new()
    $caseLines.Add("case_id`tresult`tevidence")
    foreach ($case in $cases) {
        $safeEvidence = ([string]$case.evidence).Replace("`t", ' ').Replace("`r", ' ').Replace("`n", ' ')
        $caseLines.Add("$($case.case_id)`t$($case.result)`t$safeEvidence")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'cases.tsv'), $caseLines, [Text.UTF8Encoding]::new($false))

    $resourceLines = [System.Collections.Generic.List[string]]::new()
    $resourceLines.Add("timestamp_utc`tlabel`tpid`talive`tworking_set_bytes`tprivate_memory_bytes`thandle_count`tthread_count")
    foreach ($sample in $samples) {
        $resourceLines.Add("$($sample.timestamp_utc)`t$($sample.label)`t$($sample.pid)`t$($sample.alive)`t$($sample.working_set_bytes)`t$($sample.private_memory_bytes)`t$($sample.handle_count)`t$($sample.thread_count)")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'resource-samples.tsv'), $resourceLines, [Text.UTF8Encoding]::new($false))

    $diagnosticLines = [System.Collections.Generic.List[string]]::new()
    $diagnosticLines.Add("timestamp_utc`tlabel`tschema_version`tsequence`tpid`tactive_objects`tserver_locks`tkey_sinks`tthread_sinks`tcontext_sinks`tcompositions`tactive_services`tcandidate_ui_elements`tcandidate_windows`tpointer_captures`tcan_unload")
    foreach ($sample in $diagnosticSamples) {
        $diagnosticLines.Add("$($sample.timestamp_utc)`t$($sample.label)`t$($sample.schema_version)`t$($sample.sequence)`t$($sample.pid)`t$($sample.active_objects)`t$($sample.server_locks)`t$($sample.key_sinks)`t$($sample.thread_sinks)`t$($sample.context_sinks)`t$($sample.compositions)`t$($sample.active_services)`t$($sample.candidate_ui_elements)`t$($sample.candidate_windows)`t$($sample.pointer_captures)`t$($sample.can_unload)")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'internal-state.tsv'), $diagnosticLines, [Text.UTF8Encoding]::new($false))

    @(
        "metric`tresult`tnote",
        "tsf_key_callback_latency`tnot_measured`tManual smoke does not infer input latency from operator response time",
        "commit_edit_session_latency`tnot_measured`tRequires internal timestamp instrumentation"
    ) | Set-Content -LiteralPath (Join-Path $runDirectory 'performance.tsv') -Encoding utf8

    $knownIssues = @(
        '# M0.1 Notepad smoke known issues',
        '',
        "- Run status: $runStatus.",
        '- Manual pass/fail is recorded without reading Notepad text or key content.',
        '- Context epoch and operation sequence event tracing are not yet instrumented.',
        '- Input/commit latency is not measured by this interactive collector.',
        '- Development signing and trust verification remain open.'
    )
    if ($CaseSet -eq 'Full') {
        $knownIssues += '- This smoke performs one focus transition, not the required 100-cycle focus test.'
    }
    else {
        $knownIssues += "- Case set $CaseSet is a bounded regression subset, not the full host matrix."
    }
    if ($diagnosticSamples.Count -eq 0) {
        $knownIssues += '- The collector did not observe the TIP internal counter mapping.'
    }
    elseif (-not $diagnosticFinalZero) {
        $knownIssues += '- A final all-zero internal counter snapshot was not observed before host exit; unload remains partial.'
    }
    if ($hostBinding -eq 'diagnostic_writer_rejected') {
        $knownIssues += "- TIP diagnostic writer $diagnosticWriterPid could not be bound to the controlled Notepad session."
    }
    if ($isM04CaseSet -and -not $lexiconUnlocked) {
        $knownIssues += '- The installed lexicon had a global file lock after target exit; another active CNIME host may own it, so target release is decided by target counters and process exit rather than unattributed global lock state.'
    }
    $knownIssues | Set-Content -LiteralPath (Join-Path $runDirectory 'known-issues.md') -Encoding utf8

    Write-JsonAtomically (Join-Path $runDirectory 'summary.json') ([ordered]@{
        run_id = $runId
        status = $runStatus
        completed_utc = [DateTime]::UtcNow.ToString('o')
        host = $HostName
        case_set = $CaseSet
        host_pid = if ($null -eq $hostProcess) { $null } else { $hostProcess.Id }
        initial_host_pid = $hostProcessInitialId
        host_process_rebound_from_pid = $hostProcessReboundFromPid
        host_binding = $hostBinding
        focus_outcome = $focusOutcome
        passed = @($cases | Where-Object result -eq 'passed').Count
        failed = @($cases | Where-Object result -eq 'failed').Count
        partial = @($cases | Where-Object result -eq 'partial').Count
        skipped = @($cases | Where-Object { $_.result -in @('skipped', 'not_run', 'aborted') }).Count
        diagnostics_observed = ($diagnosticSamples.Count -gt 0)
        diagnostic_writer_pid = $diagnosticWriterPid
        diagnostic_writer = $diagnosticWriterIdentity
        diagnostic_final_zero = $diagnosticFinalZero
        text_captured = $false
    })
    Write-Event 'CollectorFinished' ([ordered]@{ run_id = $runId; status = $runStatus })

    Write-Host ''
    Write-Host "采集完成：$runStatus" -ForegroundColor Cyan
    Write-Host "证据目录：$runDirectory"
    if ($null -ne $diagnosticMapping) {
        $diagnosticMapping.Dispose()
        $diagnosticMapping = $null
    }
}

if ($runStatus -in @('collector_error', 'host_exited_early', 'completed_with_failures', 'diagnostics_unavailable')) {
    exit 2
}
exit 0
