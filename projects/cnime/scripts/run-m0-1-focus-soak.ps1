[CmdletBinding()]
param(
    [ValidateRange(1, 100)]
    [int]$Cycles = 3,

    [switch]$Formal,

    [switch]$ValidateOnly,

    [ValidateSet('Focus', 'Composition')]
    [string]$Scenario = 'Focus'
)

$ErrorActionPreference = 'Stop'
$formalCycles = 100
if ($Formal -and $Cycles -ne $formalCycles) {
    throw "Formal $Scenario acceptance requires exactly $formalCycles cycles."
}
if (-not $Formal -and $Cycles -gt 10) {
    throw 'Dry-run is limited to 10 cycles; use -Formal -Cycles 100 for formal acceptance.'
}

$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$artifactRoot = Join-Path $projectRoot 'artifacts\m0-1'
$deployResultPath = Join-Path $artifactRoot 'deploy-last.json'

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

if ($null -eq ('CnimeM01FocusNative' -as [type])) {
    [string[]]$focusHelperAssemblies = @(
        Get-ChildItem -LiteralPath (Join-Path $PSHOME 'ref') -Filter '*.dll' |
            Select-Object -ExpandProperty FullName
    )
    $focusHelperAssemblies += [System.Windows.Forms.Form].Assembly.Location
    $focusHelperAssemblies += [System.Windows.Forms.Control].Assembly.Location
    $focusHelperAssemblies += [System.Drawing.Point].Assembly.Location
    $focusHelperAssemblies = @($focusHelperAssemblies | Select-Object -Unique)
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading;
using System.Windows.Forms;

public sealed class CnimeM01FocusDiagnosticMapping : IDisposable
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
        [MarshalAs(UnmanagedType.Bool)] public bool InheritHandle;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileMappingW(
        IntPtr file, ref SecurityAttributes attributes, uint protection,
        uint maximumSizeHigh, uint maximumSizeLow, string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr MapViewOfFile(
        IntPtr mapping, uint desiredAccess, uint offsetHigh, uint offsetLow, UIntPtr bytesToMap);

    [DllImport("kernel32.dll")] private static extern bool UnmapViewOfFile(IntPtr baseAddress);
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")] private static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("advapi32.dll")] private static extern IntPtr FreeSid(IntPtr sid);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string descriptor, uint revision, out IntPtr securityDescriptor,
        out uint securityDescriptorSize);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr stringSid);

    [DllImport("userenv.dll", CharSet = CharSet.Unicode)]
    private static extern int DeriveAppContainerSidFromAppContainerName(
        string packageFamilyName, out IntPtr sid);

    private CnimeM01FocusDiagnosticMapping(IntPtr handle, IntPtr view)
    {
        this.handle = handle;
        this.view = view;
    }

    public static CnimeM01FocusDiagnosticMapping Create(string packageFamilyName)
    {
        string userSid = WindowsIdentity.GetCurrent().User.Value;
        string packageSid = DerivePackageSid(packageFamilyName);
        string sddl = "D:P(A;;GA;;;" + userSid + ")";
        if (!String.IsNullOrWhiteSpace(packageSid))
        {
            sddl += "(A;;GRGW;;;" + packageSid + ")";
        }
        IntPtr descriptor;
        uint descriptorSize;
        if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl, 1, out descriptor, out descriptorSize))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot build focus diagnostic ACL");
        }
        IntPtr handle;
        try
        {
            var attributes = new SecurityAttributes {
                Length = Marshal.SizeOf<SecurityAttributes>(),
                SecurityDescriptor = descriptor,
                InheritHandle = false
            };
            handle = CreateFileMappingW(
                new IntPtr(-1), ref attributes, PageReadWrite, 0,
                WordCount * sizeof(uint), @"Local\CNIME-M0.1-Diagnostics");
        }
        finally
        {
            LocalFree(descriptor);
        }
        if (handle == IntPtr.Zero)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot create focus diagnostic mapping");
        }
        int createError = Marshal.GetLastWin32Error();
        if (createError == ErrorAlreadyExists)
        {
            CloseHandle(handle);
            throw new InvalidOperationException("Another CNIME M0.1 diagnostic collector is active");
        }
        IntPtr view = MapViewOfFile(
            handle, FileMapRead | FileMapWrite, 0, 0,
            new UIntPtr(WordCount * sizeof(uint)));
        if (view == IntPtr.Zero)
        {
            int error = Marshal.GetLastWin32Error();
            CloseHandle(handle);
            throw new Win32Exception(error, "Cannot map focus diagnostic view");
        }
        return new CnimeM01FocusDiagnosticMapping(handle, view);
    }

    public void SetTargetProcessId(int processId)
    {
        Marshal.WriteInt32(view, 12 * sizeof(uint), processId);
        Thread.MemoryBarrier();
    }

    public uint[] ReadStable()
    {
        for (int attempt = 0; attempt < 8; attempt++)
        {
            uint before = ReadWord(2);
            if ((before & 1) != 0) { Thread.Yield(); continue; }
            Thread.MemoryBarrier();
            uint[] words = new uint[WordCount];
            for (int index = 0; index < WordCount; index++) words[index] = ReadWord(index);
            Thread.MemoryBarrier();
            uint after = ReadWord(2);
            if (before == after && (after & 1) == 0) return words;
        }
        return null;
    }

    private uint ReadWord(int index)
    {
        return unchecked((uint)Marshal.ReadInt32(view, index * sizeof(uint)));
    }

    private static string DerivePackageSid(string packageFamilyName)
    {
        if (String.IsNullOrWhiteSpace(packageFamilyName)) return null;
        IntPtr sid;
        int result = DeriveAppContainerSidFromAppContainerName(packageFamilyName, out sid);
        if (result < 0) Marshal.ThrowExceptionForHR(result);
        try
        {
            IntPtr stringSid;
            if (!ConvertSidToStringSidW(sid, out stringSid))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot format package SID");
            try { return Marshal.PtrToStringUni(stringSid); }
            finally { LocalFree(stringSid); }
        }
        finally { FreeSid(sid); }
    }

    public void Dispose()
    {
        if (view != IntPtr.Zero) { UnmapViewOfFile(view); view = IntPtr.Zero; }
        if (handle != IntPtr.Zero) { CloseHandle(handle); handle = IntPtr.Zero; }
        GC.SuppressFinalize(this);
    }
}

public sealed class CnimeM01FocusPeer : IDisposable
{
    private readonly Thread thread;
    private readonly ManualResetEventSlim ready = new ManualResetEventSlim(false);
    private Form form;
    private TextBox editor;

    public CnimeM01FocusPeer()
    {
        thread = new Thread(Run);
        thread.IsBackground = true;
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        if (!ready.Wait(TimeSpan.FromSeconds(10)))
            throw new TimeoutException("Focus peer did not create its window");
    }

    private void Run()
    {
        form = new Form {
            Text = "CNIME M0.1 Focus Peer",
            Width = 420,
            Height = 180,
            StartPosition = FormStartPosition.CenterScreen,
            ShowInTaskbar = true,
            TopMost = false
        };
        editor = new TextBox { Dock = DockStyle.Fill, Multiline = true };
        form.Controls.Add(editor);
        form.Shown += delegate { editor.Focus(); ready.Set(); };
        Application.Run(form);
    }

    public IntPtr WindowHandle { get { return Invoke(delegate { return form.Handle; }); } }
    public int TextLength { get { return Invoke(delegate { return editor.TextLength; }); } }

    public void ClearAndFocus()
    {
        Invoke(delegate { editor.Clear(); editor.Focus(); return 0; });
    }

    private T Invoke<T>(Func<T> action)
    {
        if (form.InvokeRequired) return (T)form.Invoke(action);
        return action();
    }

    public void Dispose()
    {
        if (form != null && !form.IsDisposed)
        {
            try { Invoke(delegate { form.Close(); return 0; }); } catch { }
        }
        if (thread.IsAlive) thread.Join(TimeSpan.FromSeconds(5));
        ready.Dispose();
    }
}

public static class CnimeM01FocusNative
{
    private const uint InputKeyboard = 1;
    private const uint KeyUp = 0x0002;
    private const int ShowRestore = 9;

    [StructLayout(LayoutKind.Sequential)]
    private struct Input { public uint Type; public InputUnion Union; }

    [StructLayout(LayoutKind.Explicit)]
    private struct InputUnion
    {
        [FieldOffset(0)] public MouseInput Mouse;
        [FieldOffset(0)] public KeyboardInput Keyboard;
        [FieldOffset(0)] public HardwareInput Hardware;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MouseInput
    {
        public int Dx; public int Dy; public uint MouseData; public uint Flags;
        public uint Time; public UIntPtr ExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct KeyboardInput
    {
        public ushort VirtualKey; public ushort ScanCode; public uint Flags;
        public uint Time; public UIntPtr ExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct HardwareInput { public uint Message; public ushort ParamLow; public ushort ParamHigh; }

    [DllImport("user32.dll")] private static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint SendInput(uint count, Input[] inputs, int size);

    public static bool FocusWindow(IntPtr window, int timeoutMilliseconds)
    {
        ShowWindow(window, ShowRestore);
        SetForegroundWindow(window);
        var deadline = Environment.TickCount64 + timeoutMilliseconds;
        while (Environment.TickCount64 < deadline)
        {
            if (GetForegroundWindow() == window) return true;
            Thread.Sleep(10);
            SetForegroundWindow(window);
        }
        return GetForegroundWindow() == window;
    }

    public static bool IsForeground(IntPtr window) { return GetForegroundWindow() == window; }
    public static void ClearDocument() { Chord(0x11, 0x41); Key(0x2E); }
    public static void TypeNihao()
    {
        foreach (ushort key in new ushort[] { 0x4E, 0x49, 0x48, 0x41, 0x4F })
        {
            Key(key); Thread.Sleep(12);
        }
    }
    public static void CommitSpace() { Key(0x20); }

    private static void Chord(ushort modifier, ushort key)
    {
        KeyDown(modifier); Key(key); KeyUpKey(modifier);
    }

    private static void Key(ushort key) { KeyDown(key); KeyUpKey(key); }
    private static void KeyDown(ushort key) { Send(key, 0); }
    private static void KeyUpKey(ushort key) { Send(key, KeyUp); }

    private static void Send(ushort key, uint flags)
    {
        var input = new Input {
            Type = InputKeyboard,
            Union = new InputUnion {
                Keyboard = new KeyboardInput { VirtualKey = key, Flags = flags }
            }
        };
        if (SendInput(1, new Input[] { input }, Marshal.SizeOf<Input>()) != 1)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "SendInput failed");
    }
}
'@ -ReferencedAssemblies $focusHelperAssemblies
}

function Write-JsonAtomically([string]$Path, [object]$Value) {
    $temporary = "$Path.tmp-$PID"
    $Value | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $temporary -Encoding utf8
    Move-Item -LiteralPath $temporary -Destination $Path -Force
}

function Get-InstalledState {
    if (-not (Test-Path -LiteralPath $deployResultPath -PathType Leaf)) {
        throw "Deployment record is missing: $deployResultPath"
    }
    $deploy = Get-Content -LiteralPath $deployResultPath -Raw | ConvertFrom-Json
    $dll = [IO.Path]::GetFullPath([string]$deploy.registered_dll)
    if ($deploy.status -ne 'succeeded' -or -not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        throw 'The current M0.1 deployment is not usable.'
    }
    $tool = Join-Path (Split-Path -Parent $dll) 'cnime-tipctl.exe'
    $status = ((& $tool status --json) -join [Environment]::NewLine) | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or -not $status.complete) {
        throw 'M0.1 registration is incomplete.'
    }
    return [ordered]@{
        dll = $dll
        dll_sha256 = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToUpperInvariant()
        tool = $tool
        registration = $status
        deploy = $deploy
    }
}

function Wait-ForNotepadProcess([System.Diagnostics.Process]$Started, [int[]]$Existing, [DateTime]$After) {
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    while ([DateTime]::UtcNow -lt $deadline) {
        $candidate = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue |
            Where-Object { $_.Id -notin $Existing -and $_.StartTime.ToUniversalTime() -ge $After.AddSeconds(-2) } |
            Sort-Object StartTime -Descending) |
            Where-Object {
                try {
                    $_.Refresh()
                    -not $_.HasExited -and $_.MainWindowHandle -ne 0
                }
                catch { $false }
            } |
            Select-Object -First 1
        if ($null -ne $candidate) { return $candidate }
        Start-Sleep -Milliseconds 100
    }
    throw 'Notepad did not expose a visible main window within 12 seconds.'
}

function Get-NotepadDocument([IntPtr]$Window) {
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($Window)
    $condition = New-Object System.Windows.Automation.AndCondition(
        (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::Document)),
        (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ClassNameProperty,
            'RichEditD2DPT')))
    $document = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
    if ($null -eq $document) { throw 'Notepad document UIA element was not found.' }
    return $document
}

function Get-ControlledDocumentText([System.Windows.Automation.AutomationElement]$Document) {
    $pattern = $Document.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
    return ([System.Windows.Automation.ValuePattern]$pattern).Current.Value
}

function Get-DiagnosticSnapshot([string]$Label) {
    $words = $diagnosticMapping.ReadStable()
    if ($null -eq $words -or $words[0] -ne 0x4D494E43 -or $words[1] -notin @(1, 2, 3)) { return $null }
    return [ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        label = $Label
        schema_version = $words[1]
        sequence = $words[2]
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

function Wait-ForActiveComposition([int]$Cycle) {
    $deadline = [DateTime]::UtcNow.AddSeconds(2)
    while ([DateTime]::UtcNow -lt $deadline) {
        $snapshot = Get-DiagnosticSnapshot "cycle_${Cycle}_preedit"
        if ($null -ne $snapshot -and $snapshot.compositions -eq 1) {
            $diagnosticMapping.SetTargetProcessId([int]$snapshot.pid)
            return $snapshot
        }
        Start-Sleep -Milliseconds 20
    }
    return $null
}

function Add-DiagnosticSample([object]$Snapshot) {
    if ($null -ne $Snapshot) { $diagnosticSamples.Add($Snapshot) }
}

function Add-ResourceSample([string]$Label) {
    $notepad.Refresh()
    $resourceSamples.Add([ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        label = $Label
        pid = $notepad.Id
        working_set_bytes = $notepad.WorkingSet64
        private_memory_bytes = $notepad.PrivateMemorySize64
        handle_count = $notepad.HandleCount
        thread_count = $notepad.Threads.Count
    })
}

function Wait-ForDiagnosticQuiescence {
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    $last = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        $last = Get-DiagnosticSnapshot 'after_host_close'
        if ($null -ne $last -and
            $last.active_objects -eq 0 -and
            $last.server_locks -eq 0 -and
            $last.key_sinks -eq 0 -and
            $last.thread_sinks -eq 0 -and
            $last.context_sinks -eq 0 -and
            $last.compositions -eq 0 -and
            $last.active_services -eq 0 -and
            $last.candidate_ui_elements -eq 0 -and
            $last.candidate_windows -eq 0 -and
            $last.pointer_captures -eq 0 -and
            $last.can_unload) {
            return $last
        }
        Start-Sleep -Milliseconds 50
    }
    return $last
}

$installed = Get-InstalledState
if ($ValidateOnly) {
    [ordered]@{
        status = 'validated'
        scenario = $Scenario
        dll = $installed.dll
        dll_sha256 = $installed.dll_sha256
        registration_complete = [bool]$installed.registration.complete
        ui_automation_available = ($null -ne ('System.Windows.Automation.AutomationElement' -as [type]))
        focus_native_available = ($null -ne ('CnimeM01FocusNative' -as [type]))
    } | ConvertTo-Json -Depth 4
    return
}
$existing = @(Get-Process -Name Notepad -ErrorAction SilentlyContinue)
if ($existing.Count -gt 0) {
    throw 'Close all existing Notepad windows before running the controlled focus test.'
}

$scenarioSlug = if ($Scenario -eq 'Focus') { 'focus' } else { 'composition' }
$runId = "{0}-notepad-{1}-{2:D4}" -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $scenarioSlug, $Cycles
$runDirectory = Join-Path $artifactRoot $runId
New-Item -ItemType Directory -Path $runDirectory -ErrorAction Stop | Out-Null
$eventsPath = Join-Path $runDirectory 'events.jsonl'
$controlledDocumentName = if ($Scenario -eq 'Focus') { 'notepad-focus.txt' } else { 'notepad-composition.txt' }
$testDocument = Join-Path $runDirectory $controlledDocumentName
[IO.File]::WriteAllBytes($testDocument, [byte[]]@())

$cycleResults = [System.Collections.Generic.List[object]]::new()
$diagnosticSamples = [System.Collections.Generic.List[object]]::new()
$resourceSamples = [System.Collections.Generic.List[object]]::new()
$diagnosticMapping = $null
$peer = $null
$notepad = $null
$started = $null
$runStatus = 'running'
$strategy = $null
$writerIdentities = @{}
$finalQuiescent = $false

function Write-Event([string]$EventName, [object]$Data) {
    ([ordered]@{
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        event = $EventName
        data = $Data
        text_captured = $false
    } | ConvertTo-Json -Compress -Depth 8) | Add-Content -LiteralPath $eventsPath -Encoding utf8
}

Write-JsonAtomically (Join-Path $runDirectory 'build-manifest.json') ([ordered]@{
    run_id = $runId
    dll = $installed.dll
    dll_sha256 = $installed.dll_sha256
    target = 'x86_64-pc-windows-msvc'
    signature = 'not_verified'
})
Write-JsonAtomically (Join-Path $runDirectory 'registration.json') ([ordered]@{
    run_id = $runId
    complete = [bool]$installed.registration.complete
    path = [string]$installed.registration.path
})

try {
    $diagnosticMapping = [CnimeM01FocusDiagnosticMapping]::Create('Microsoft.WindowsNotepad_8wekyb3d8bbwe')
    if ($Scenario -eq 'Focus') { $peer = [CnimeM01FocusPeer]::new() }
    $existingIds = @($existing | Select-Object -ExpandProperty Id)
    $launchTime = [DateTime]::UtcNow
    $started = Start-Process -FilePath 'notepad.exe' -ArgumentList @($testDocument) -PassThru
    $notepad = Wait-ForNotepadProcess $started $existingIds $launchTime
    Start-Sleep -Milliseconds 700
    $notepad.Refresh()
    $notepadWindow = [IntPtr]$notepad.MainWindowHandle
    if ($notepadWindow -eq [IntPtr]::Zero) { throw 'Notepad did not expose a main window.' }
    $document = Get-NotepadDocument $notepadWindow
    $consoleWindow = [CnimeM01FocusNative]::GetConsoleWindow()
    if ($consoleWindow -eq [IntPtr]::Zero) { throw 'The interactive collector console window is unavailable.' }

    Write-Event 'M01SoakStarted' ([ordered]@{
        run_id = $runId
        scenario = $Scenario
        cycles = $Cycles
        formal = [bool]$Formal
        notepad_pid = $notepad.Id
        notepad_version = [string]$notepad.MainModule.FileVersionInfo.FileVersion
    })
    Write-JsonAtomically (Join-Path $runDirectory 'environment.json') ([ordered]@{
        run_id = $runId
        timestamp_utc = [DateTime]::UtcNow.ToString('o')
        os_version = [Environment]::OSVersion.VersionString
        os_architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        process_architecture = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
        powershell_version = $PSVersionTable.PSVersion.ToString()
        host = [ordered]@{
            name = 'Notepad'
            pid = $notepad.Id
            file_version = [string]$notepad.MainModule.FileVersionInfo.FileVersion
            controlled_document = $controlledDocumentName
        }
        focus_peer = if ($Scenario -eq 'Focus') { 'CNIME M0.1 Focus Peer' } else { $null }
    })

    [void][CnimeM01FocusNative]::FocusWindow($notepadWindow, 2000)
    $document.SetFocus()
    Write-Host ''
    $scenarioTitle = if ($Scenario -eq 'Focus') { '焦点切换' } else { 'composition soak' }
    Write-Host "CNIME M0.1 - Notepad $scenarioTitle 自动化" -ForegroundColor Cyan
    Write-Host '1. 在受控空白 Notepad 中用 Win+Space 选择 CNIME M0.1。'
    Write-Host '2. 不要输入文字；Alt+Tab 回到本窗口后按 Enter。'
    if ($Scenario -eq 'Focus') {
        Write-Host '3. 白色 Focus Peer 由采集器控制，不要手工输入或关闭。'
    }
    Write-Host '4. 自动化运行时不要操作键盘或鼠标；任何前台窗口不匹配都会立即停止。'
    [void](Read-Host '准备完成')

    for ($cycle = 1; $cycle -le $Cycles; $cycle++) {
        $stopwatch = [Diagnostics.Stopwatch]::StartNew()
        $diagnosticMapping.SetTargetProcessId(0)
        if (-not [CnimeM01FocusNative]::FocusWindow($notepadWindow, 2000)) {
            throw "Cycle $cycle could not focus Notepad."
        }
        $document.SetFocus()
        Start-Sleep -Milliseconds 40
        if (-not [CnimeM01FocusNative]::IsForeground($notepadWindow)) {
            throw "Cycle $cycle foreground guard rejected document clearing."
        }
        [CnimeM01FocusNative]::ClearDocument()
        Start-Sleep -Milliseconds 35
        if ((Get-ControlledDocumentText $document).Length -ne 0) {
            throw "Cycle $cycle could not establish an empty controlled document."
        }
        if (-not [CnimeM01FocusNative]::IsForeground($notepadWindow)) {
            throw "Cycle $cycle foreground guard rejected fixed input."
        }
        [CnimeM01FocusNative]::TypeNihao()
        $preedit = Wait-ForActiveComposition $cycle
        if ($null -eq $preedit) {
            throw "Cycle $cycle did not observe an owned composition; verify CNIME M0.1 is active."
        }
        Add-DiagnosticSample $preedit
        if (-not $writerIdentities.ContainsKey([string]$preedit.pid)) {
            $writer = Get-Process -Id ([int]$preedit.pid) -ErrorAction SilentlyContinue
            $writerIdentities[[string]$preedit.pid] = [ordered]@{
                pid = $preedit.pid
                process_name = if ($null -eq $writer) { $null } else { [string]$writer.ProcessName }
            }
        }

        if ($Scenario -eq 'Focus') {
            $peer.ClearAndFocus()
            if (-not [CnimeM01FocusNative]::FocusWindow($peer.WindowHandle, 2000)) {
                throw "Cycle $cycle could not focus the controlled peer."
            }
            $peer.ClearAndFocus()
            Start-Sleep -Milliseconds 80
            $afterLoss = Get-DiagnosticSnapshot "cycle_${cycle}_after_focus_loss"
            Add-DiagnosticSample $afterLoss
            if ($null -eq $afterLoss -or $afterLoss.pid -ne $preedit.pid) {
                throw "Cycle $cycle lost its diagnostic writer."
            }
            $notepadAfterLoss = Get-ControlledDocumentText $document
            if ($afterLoss.compositions -eq 1) {
                $outcome = 'retained_in_original_context'
            }
            elseif ($afterLoss.compositions -eq 0 -and $notepadAfterLoss -eq '你好') {
                $outcome = 'committed_in_original_context'
            }
            elseif ($afterLoss.compositions -eq 0 -and $notepadAfterLoss.Length -eq 0) {
                $outcome = 'cancelled_in_original_context'
            }
            elseif ($afterLoss.compositions -eq 0 -and $notepadAfterLoss -eq 'nihao') {
                $outcome = 'raw_preedit_leaked_in_original_context'
            }
            else {
                $outcome = 'abnormal'
            }
        }
        else {
            if (-not [CnimeM01FocusNative]::IsForeground($notepadWindow)) {
                throw "Cycle $cycle foreground guard rejected composition commit."
            }
            [CnimeM01FocusNative]::CommitSpace()
            $deadline = [DateTime]::UtcNow.AddSeconds(2)
            $afterLoss = $null
            while ([DateTime]::UtcNow -lt $deadline) {
                $afterLoss = Get-DiagnosticSnapshot "cycle_${cycle}_after_commit"
                if ($null -ne $afterLoss -and $afterLoss.pid -eq $preedit.pid -and
                    $afterLoss.compositions -eq 0) {
                    break
                }
                Start-Sleep -Milliseconds 20
            }
            Add-DiagnosticSample $afterLoss
            if ($null -eq $afterLoss -or $afterLoss.pid -ne $preedit.pid) {
                throw "Cycle $cycle lost its diagnostic writer after commit."
            }
            $notepadAfterLoss = Get-ControlledDocumentText $document
            $outcome = if ($afterLoss.compositions -eq 0 -and $notepadAfterLoss -eq '你好') {
                'committed_probe'
            }
            else {
                'abnormal'
            }
        }

        if (-not [CnimeM01FocusNative]::FocusWindow($notepadWindow, 2000)) {
            throw "Cycle $cycle could not restore Notepad focus."
        }
        $document.SetFocus()
        Start-Sleep -Milliseconds 50
        if ($outcome -eq 'retained_in_original_context') {
            if (-not [CnimeM01FocusNative]::IsForeground($notepadWindow)) {
                throw "Cycle $cycle foreground guard rejected commit."
            }
            [CnimeM01FocusNative]::CommitSpace()
            Start-Sleep -Milliseconds 60
        }
        $finalText = Get-ControlledDocumentText $document
        $expectedFinal = if ($outcome -eq 'cancelled_in_original_context') { '' } else { '你好' }
        $peerLength = if ($null -eq $peer) { 0 } else { $peer.TextLength }
        $result = if ($outcome -ne 'abnormal' -and $finalText -eq $expectedFinal -and $peerLength -eq 0) {
            'passed'
        }
        else {
            'failed'
        }
        if ($null -eq $strategy -and $result -eq 'passed') { $strategy = $outcome }
        if ($null -ne $strategy -and $outcome -ne $strategy) { $result = 'failed' }

        $stopwatch.Stop()
        $cycleResults.Add([ordered]@{
            cycle = $cycle
            result = $result
            focus_outcome = $outcome
            diagnostic_writer_pid = $preedit.pid
            composition_before_loss = $preedit.compositions
            composition_after_loss = $afterLoss.compositions
            peer_text_length = $peerLength
            original_text_length_after_loss = $notepadAfterLoss.Length
            original_text_was_raw_fixture = ($notepadAfterLoss -eq 'nihao')
            elapsed_ms = $stopwatch.ElapsedMilliseconds
        })
        Write-Event 'M01CycleCompleted' ([ordered]@{
            cycle = $cycle
            scenario = $Scenario
            result = $result
            observed_strategy = $outcome
            writer_pid = $preedit.pid
            composition_after_action = $afterLoss.compositions
            peer_text_length = $peerLength
            original_text_length_after_action = $notepadAfterLoss.Length
            original_text_was_raw_fixture = ($notepadAfterLoss -eq 'nihao')
            elapsed_ms = $stopwatch.ElapsedMilliseconds
        })
        if ($cycle -eq 1 -or $cycle % 10 -eq 0) { Add-ResourceSample "after_cycle_$cycle" }
        if ($result -ne 'passed') {
            $runStatus = 'failed'
            break
        }
    }

    if ($runStatus -eq 'running') { $runStatus = 'passed' }
    if ([CnimeM01FocusNative]::FocusWindow($notepadWindow, 2000)) {
        $document.SetFocus()
        [CnimeM01FocusNative]::ClearDocument()
    }
    [void][CnimeM01FocusNative]::FocusWindow($consoleWindow, 2000)
    Write-Host ''
    Write-Host "自动化完成：$runStatus；策略：$strategy" -ForegroundColor Cyan
    Write-Host '请在 Notepad 中用 Win+Space 切换离开 CNIME M0.1，然后关闭该受控窗口。'
    [void](Read-Host '关闭后按 Enter 收口证据')
    $quiescent = Wait-ForDiagnosticQuiescence
    Add-DiagnosticSample $quiescent
    $finalQuiescent = $null -ne $quiescent -and
        $quiescent.active_objects -eq 0 -and
        $quiescent.server_locks -eq 0 -and
        $quiescent.key_sinks -eq 0 -and
        $quiescent.thread_sinks -eq 0 -and
        $quiescent.context_sinks -eq 0 -and
        $quiescent.compositions -eq 0 -and
        $quiescent.active_services -eq 0 -and
        $quiescent.candidate_ui_elements -eq 0 -and
        $quiescent.candidate_windows -eq 0 -and
        $quiescent.pointer_captures -eq 0 -and
        $quiescent.can_unload
}
catch {
    $runStatus = 'collector_error'
    Write-Event 'M01SoakError' ([ordered]@{
        category = $_.Exception.GetType().Name
        message = $_.Exception.Message
    })
    Write-Warning $_.Exception.Message
}
finally {
    if ($null -ne $notepad) {
        try {
            $notepad.Refresh()
            if (-not $notepad.HasExited) { [void]$notepad.CloseMainWindow() }
        }
        catch { }
    }
    if ($null -ne $started -and ($null -eq $notepad -or $started.Id -ne $notepad.Id)) {
        try {
            $started.Refresh()
            if (-not $started.HasExited) {
                [void]$started.CloseMainWindow()
                if (-not $started.WaitForExit(1500)) { $started.Kill() }
            }
        }
        catch { }
    }
    if ($null -ne $peer) { $peer.Dispose() }
    if ($null -ne $diagnosticMapping) { $diagnosticMapping.Dispose() }

    $cycleLines = [System.Collections.Generic.List[string]]::new()
    $cycleLines.Add("cycle`tresult`tobserved_strategy`tdiagnostic_writer_pid`tcomposition_before_action`tcomposition_after_action`tpeer_text_length`toriginal_text_length_after_action`toriginal_text_was_raw_fixture`telapsed_ms")
    foreach ($item in $cycleResults) {
        $cycleLines.Add("$($item.cycle)`t$($item.result)`t$($item.focus_outcome)`t$($item.diagnostic_writer_pid)`t$($item.composition_before_loss)`t$($item.composition_after_loss)`t$($item.peer_text_length)`t$($item.original_text_length_after_loss)`t$($item.original_text_was_raw_fixture)`t$($item.elapsed_ms)")
    }
    $cycleFileName = if ($Scenario -eq 'Focus') { 'focus-cycles.tsv' } else { 'composition-cycles.tsv' }
    [IO.File]::WriteAllLines((Join-Path $runDirectory $cycleFileName), $cycleLines, [Text.UTF8Encoding]::new($false))

    $caseLines = [System.Collections.Generic.List[string]]::new()
    $caseLines.Add("case_id`tcycle`tresult`tobserved_strategy")
    $caseBase = if ($Scenario -eq 'Focus') { 'M01-FOCUS-001' } else { 'M01-SOAK-001' }
    $caseWidth = if ($Scenario -eq 'Focus') { 3 } else { 4 }
    foreach ($item in $cycleResults) {
        $caseLines.Add(("{0}/{1}`t{2}`t{3}`t{4}" -f $caseBase, $item.cycle.ToString("D$caseWidth"), $item.cycle, $item.result, $item.focus_outcome))
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'cases.tsv'), $caseLines, [Text.UTF8Encoding]::new($false))

    $performanceLines = [System.Collections.Generic.List[string]]::new()
    $performanceLines.Add("cycle`tmetric`tvalue`tunit")
    $elapsedMetric = if ($Scenario -eq 'Focus') { 'focus_cycle_elapsed' } else { 'composition_cycle_elapsed' }
    foreach ($item in $cycleResults) {
        $performanceLines.Add("$($item.cycle)`t$elapsedMetric`t$($item.elapsed_ms)`tms")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'performance.tsv'), $performanceLines, [Text.UTF8Encoding]::new($false))

    $diagnosticLines = [System.Collections.Generic.List[string]]::new()
    $diagnosticLines.Add("timestamp_utc`tlabel`tschema_version`tsequence`tpid`tactive_objects`tserver_locks`tkey_sinks`tthread_sinks`tcontext_sinks`tcompositions`tactive_services`tcandidate_ui_elements`tcandidate_windows`tpointer_captures`tcan_unload")
    foreach ($item in $diagnosticSamples) {
        $diagnosticLines.Add("$($item.timestamp_utc)`t$($item.label)`t$($item.schema_version)`t$($item.sequence)`t$($item.pid)`t$($item.active_objects)`t$($item.server_locks)`t$($item.key_sinks)`t$($item.thread_sinks)`t$($item.context_sinks)`t$($item.compositions)`t$($item.active_services)`t$($item.candidate_ui_elements)`t$($item.candidate_windows)`t$($item.pointer_captures)`t$($item.can_unload)")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'internal-state.tsv'), $diagnosticLines, [Text.UTF8Encoding]::new($false))

    $resourceLines = [System.Collections.Generic.List[string]]::new()
    $resourceLines.Add("timestamp_utc`tlabel`tpid`tworking_set_bytes`tprivate_memory_bytes`thandle_count`tthread_count")
    foreach ($item in $resourceSamples) {
        $resourceLines.Add("$($item.timestamp_utc)`t$($item.label)`t$($item.pid)`t$($item.working_set_bytes)`t$($item.private_memory_bytes)`t$($item.handle_count)`t$($item.thread_count)")
    }
    [IO.File]::WriteAllLines((Join-Path $runDirectory 'resource-samples.tsv'), $resourceLines, [Text.UTF8Encoding]::new($false))

    Write-JsonAtomically (Join-Path $runDirectory 'summary.json') ([ordered]@{
        run_id = $runId
        scenario = $Scenario
        status = $runStatus
        formal = [bool]$Formal
        requested_cycles = $Cycles
        completed_cycles = $cycleResults.Count
        passed_cycles = @($cycleResults | Where-Object result -eq 'passed').Count
        failed_cycles = @($cycleResults | Where-Object result -ne 'passed').Count
        focus_strategy = $strategy
        observed_strategy = $strategy
        final_diagnostics_quiescent = $finalQuiescent
        diagnostic_writers = @($writerIdentities.Values)
        text_captured = $false
    })
    Write-JsonAtomically (Join-Path $runDirectory 'uninstall.json') ([ordered]@{
        run_id = $runId
        status = 'not_run'
        reason = "$Scenario acceptance does not unregister or remove the active development installation."
    })
    $knownIssuesTitle = if ($Scenario -eq 'Focus') { 'focus-soak' } else { 'composition-soak' }
    $scopeIssue = if ($Scenario -eq 'Focus') {
        'This validates Notepad plus one controlled WinForms peer; the remaining P0 host matrix is separate.'
    }
    else {
        'This validates the fixed nihao/你好 commit fixture in Notepad; varied composition actions remain separate.'
    }
    @(
        "# M0.1 $knownIssuesTitle known issues",
        '',
        "- Run status: $runStatus.",
        '- The verifier compares only fixed fixture values in memory and does not persist document text.',
        "- $scopeIssue",
        '- Input callback and edit-session latency instrumentation remains open.'
    ) | Set-Content -LiteralPath (Join-Path $runDirectory 'known-issues.md') -Encoding utf8
    Write-Event 'M01SoakFinished' ([ordered]@{ scenario = $Scenario; status = $runStatus; completed_cycles = $cycleResults.Count })
    Write-Host "证据目录：$runDirectory"
}

if ($runStatus -ne 'passed') { exit 2 }
exit 0
