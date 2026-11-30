using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Security;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Xml;
using Microsoft.Win32;

// The invoking user's half of install and uninstall (deploy-m0-5.ps1, uninstall-m0-5.ps1 and
// install-manongime.ps1 before docs/124): the model host, its logon task, the language list,
// the Start menu entry and personal data. It runs unelevated, as the account that will type.
internal static partial class Hosts
{
    static readonly string[] Names = { "MaNongImeHost", "ime-host-windows" };
    const int ExitTimeoutMilliseconds = 3000;

    // Processes running exactly this executable: the supervisor and its worker.
    internal static List<Process> Owned(string hostPath)
    {
        var owned = new List<Process>();
        if (String.IsNullOrEmpty(hostPath)) return owned;
        foreach (string name in Names) {
            foreach (Process process in Process.GetProcessesByName(name)) {
                if (Native.SamePath(Native.ProcessPath(process.Id), hostPath)) owned.Add(process);
            }
        }
        return owned;
    }

    static int SameSessionCount()
    {
        int count = 0;
        foreach (string name in Names) {
            foreach (Process process in Process.GetProcessesByName(name)) if (InThisSession(process)) count++;
        }
        return count;
    }

    // A process that exits while it is inspected no longer counts.
    internal static bool InThisSession(Process process)
    {
        try { return process.SessionId == Process.GetCurrentProcess().SessionId; }
        catch (InvalidOperationException) { return false; }
        catch (Win32Exception) { return false; }
    }

    // Asks the session's host to shut down (ShutdownRequest/ShutdownAck), whichever version it is.
    internal static JObject Stop(string hostPath)
    {
        if (String.IsNullOrEmpty(hostPath) || !File.Exists(hostPath))
            return new JObject { { "stopped", false }, { "was_running", false }, { "reason", "host-not-installed" } };
        bool running = Owned(hostPath).Count > 0 || SameSessionCount() > 0;
        ProcessResult result = Native.Run(hostPath, new[] { "--shutdown-existing", "true", "--accept-timeout-ms", "500", "--io-timeout-ms", "500" }, 30000);
        DateTime deadline = DateTime.UtcNow.AddMilliseconds(ExitTimeoutMilliseconds);
        if (result.ExitCode != 0) {
            // A host can exit after discovery but before the shutdown handshake completes.
            do {
                if (SameSessionCount() == 0)
                    return new JObject { { "stopped", running }, { "was_running", running }, { "reason", running ? "exited-during-shutdown" : "host-not-running" } };
                Thread.Sleep(50);
            } while (DateTime.UtcNow < deadline);
            throw new InvalidOperationException("Graceful same-session model-host shutdown failed with exit code " + result.ExitCode + ". " + result.Output);
        }
        Match server = Regex.Match(result.Output, @"server_pid=(\d+)");
        if (!server.Success) throw new InvalidOperationException("Model host acknowledged shutdown without reporting its server PID.");
        int serverPid = Int32.Parse(server.Groups[1].Value);
        do {
            if (!IsRunning(serverPid) && Owned(hostPath).Count == 0)
                return new JObject { { "stopped", true }, { "was_running", true }, { "reason", "shutdown-acknowledged" }, { "process_id", serverPid } };
            Thread.Sleep(50);
        } while (DateTime.UtcNow < deadline);
        throw new InvalidOperationException("Model host acknowledged shutdown but did not exit within " + ExitTimeoutMilliseconds + " ms.");
    }

    static bool IsRunning(int processId)
    {
        try { using (Process process = Process.GetProcessById(processId)) return !process.HasExited; }
        catch (ArgumentException) { return false; }
        catch (InvalidOperationException) { return false; }
        catch (Win32Exception) { return true; }
    }
}

// Per-user startup: the logon task (and the Run value it replaced), through the Task Scheduler's
// own COM interface instead of the ScheduledTasks PowerShell module.
internal static class Startup
{
    internal const string TaskName = "MaNongImeModelHost";
    const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    const string Description = "Starts the per-user MaNongIme model host after logon.";
    const int CreateOrUpdate = 6;
    const int InteractiveToken = 3;
    const int StateReady = 3;
    const int StateRunning = 4;
    const int HasNotRun = 0x41303;
    const int StillRunning = 0x41301;
    const string TaskNamespace = "http://schemas.microsoft.com/windows/2004/02/mit/task";

    internal sealed class Snapshot
    {
        internal readonly Dictionary<string, string> Run = new Dictionary<string, string>();
        internal readonly Dictionary<string, string> Tasks = new Dictionary<string, string>();

        internal JObject Describe()
        {
            var entries = new JObject();
            foreach (string name in Run.Keys) {
                entries.Add(name, new JObject {
                    { "run_present", Run[name] != null },
                    { "task_present", Tasks[name] != null },
                    { "task_execute", Tasks[name] == null ? null : Action(Tasks[name])[0] } });
            }
            return entries;
        }
    }

    // Everything restore needs, verbatim: the Run command line and the task's registered XML.
    internal static Snapshot Capture(params string[] names)
    {
        var snapshot = new Snapshot();
        foreach (string name in names) {
            snapshot.Run[name] = RunValue(name);
            snapshot.Tasks[name] = TaskXml(name);
        }
        return snapshot;
    }

    internal static void Restore(Snapshot snapshot)
    {
        foreach (string name in snapshot.Run.Keys) {
            if (snapshot.Run[name] == null) DeleteRunValue(name);
            else using (RegistryKey key = Registry.CurrentUser.CreateSubKey(RunKey)) key.SetValue(name, snapshot.Run[name], RegistryValueKind.String);
            string xml = snapshot.Tasks[name];
            if (xml == null) DeleteTask(name);
            else {
                StopTask(name);
                Folder().RegisterTask(name, xml, CreateOrUpdate, null, null, InteractiveToken, null);
            }
            if (RunValue(name) != snapshot.Run[name] || (TaskXml(name) != null) != (xml != null))
                throw new InvalidOperationException("Per-user startup restoration verification failed: " + name);
        }
    }

    // Starts a restored task if it exists; used to bring a previous host back after a failure.
    internal static bool StartIfPresent(string name)
    {
        dynamic task = FindTask(name);
        if (task == null) return false;
        if ((int)task.State != StateRunning) task.Run(null);
        return true;
    }

    internal static string RunValue(string name)
    {
        using (RegistryKey key = Registry.CurrentUser.OpenSubKey(RunKey)) {
            object value = key == null ? null : key.GetValue(name);
            return value == null ? null : value.ToString();
        }
    }

    internal static void DeleteRunValue(string name)
    {
        using (RegistryKey key = Registry.CurrentUser.OpenSubKey(RunKey, true)) {
            if (key != null) key.DeleteValue(name, false);
        }
    }

    static dynamic Folder()
    {
        dynamic service = Activator.CreateInstance(Type.GetTypeFromProgID("Schedule.Service"));
        service.Connect();
        return service.GetFolder("\\");
    }

    static dynamic FindTask(string name)
    {
        try { return Folder().GetTask(name); }
        catch (Exception error) {
            // The COM binder turns these HRESULTs into FileNotFoundException and DirectoryNotFoundException.
            if (error.HResult == unchecked((int)0x80070002) || error.HResult == unchecked((int)0x80070003)) return null;
            throw;
        }
    }

    internal static string TaskXml(string name)
    {
        dynamic task = FindTask(name);
        return task == null ? null : (string)task.Xml;
    }

    internal static bool TaskRunning(string name)
    {
        dynamic task = FindTask(name);
        return task != null && (int)task.State == StateRunning;
    }

    internal static void DeleteTask(string name)
    {
        if (FindTask(name) == null) return;
        StopTask(name);
        Folder().DeleteTask(name, 0);
    }

    // The launcher or wrapper of a stopped host may still be exiting; never leave it waiting.
    static void StopTask(string name)
    {
        dynamic task = FindTask(name);
        if (task != null && (int)task.State == StateRunning) task.Stop(0);
    }

    // Command, arguments and working directory of the task's first action.
    internal static string[] Action(string xml)
    {
        var document = new XmlDocument();
        document.LoadXml(xml);
        var names = new XmlNamespaceManager(document.NameTable);
        names.AddNamespace("t", TaskNamespace);
        var result = new string[3];
        string[] fields = { "Command", "Arguments", "WorkingDirectory" };
        for (int index = 0; index < fields.Length; index++) {
            XmlNode node = document.SelectSingleNode("/t:Task/t:Actions/t:Exec/t:" + fields[index], names);
            result[index] = node == null ? null : node.InnerText;
        }
        return result;
    }

    // Whether the saved task or Run value starts something below root.
    internal static bool PointsInto(Snapshot snapshot, string name, string root)
    {
        return TaskPointsInto(snapshot, name, root) || CommandPointsInto(snapshot.Run[name], root);
    }

    internal static bool TaskPointsInto(Snapshot snapshot, string name, string root)
    {
        string xml = snapshot.Tasks[name];
        if (xml == null) return false;
        foreach (string part in Action(xml)) if (CommandPointsInto(part, root)) return true;
        return false;
    }

    static bool CommandPointsInto(string text, string root)
    {
        if (text == null) return false;
        string folder = Native.FullPath(root);
        if (String.Equals(text.Trim('"').TrimEnd('\\'), folder, StringComparison.OrdinalIgnoreCase)) return true;
        // The PowerShell wrapper names the host inside its encoded command.
        return text.IndexOf(folder + "\\", StringComparison.OrdinalIgnoreCase) >= 0 ||
            Decoded(text).IndexOf(folder + "\\", StringComparison.OrdinalIgnoreCase) >= 0;
    }

    static string Decoded(string commandLine)
    {
        Match encoded = Regex.Match(commandLine, @"-EncodedCommand\s+([A-Za-z0-9+/=]+)");
        if (!encoded.Success) return "";
        try { return Encoding.Unicode.GetString(Convert.FromBase64String(encoded.Groups[1].Value)); }
        catch (FormatException) { return ""; }
    }

    // The task Register-ScheduledTask created before docs/124, now running the launcher directly.
    internal static string NewTaskXml(string command, string arguments, string workingDirectory)
    {
        WindowsIdentity user = WindowsIdentity.GetCurrent();
        return "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n" +
            "<Task version=\"1.3\" xmlns=\"" + TaskNamespace + "\">\n" +
            "  <RegistrationInfo><Description>" + Description + "</Description></RegistrationInfo>\n" +
            "  <Triggers><LogonTrigger><Delay>PT10S</Delay><UserId>" + SecurityElement.Escape(user.Name) + "</UserId></LogonTrigger></Triggers>\n" +
            "  <Principals><Principal id=\"Author\"><UserId>" + user.User.Value + "</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\n" +
            "  <Settings>\n" +
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n" +
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n" +
            "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n" +
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n" +
            "    <RestartOnFailure><Count>3</Count><Interval>PT1M</Interval></RestartOnFailure>\n" +
            "    <StartWhenAvailable>true</StartWhenAvailable>\n" +
            "    <IdleSettings><Duration>PT10M</Duration><WaitTimeout>PT1H</WaitTimeout><StopOnIdleEnd>true</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>\n" +
            "    <UseUnifiedSchedulingEngine>true</UseUnifiedSchedulingEngine>\n" +
            "  </Settings>\n" +
            "  <Actions Context=\"Author\"><Exec>" +
            "<Command>" + SecurityElement.Escape(command) + "</Command>" +
            "<Arguments>" + SecurityElement.Escape(arguments) + "</Arguments>" +
            "<WorkingDirectory>" + SecurityElement.Escape(workingDirectory) + "</WorkingDirectory>" +
            "</Exec></Actions>\n" +
            "</Task>\n";
    }

    // Replaces the Run value and any earlier task with one that runs the launcher at logon.
    internal static void Register(string name, string command, string arguments, string workingDirectory)
    {
        // A console program here is an empty window at every logon (docs/148).
        if (!Native.IsWindowsGuiProgram(command))
            throw new InvalidOperationException("The logon task must not start a console program: " + command);
        DeleteRunValue(name);
        StopTask(name);
        Folder().RegisterTask(name, NewTaskXml(command, arguments, workingDirectory), CreateOrUpdate, null, null, InteractiveToken, null);
        string xml = TaskXml(name);
        if (xml == null) throw new InvalidOperationException("Per-user model-host scheduled startup verification failed.");
        string[] action = Action(xml);
        var document = new XmlDocument();
        document.LoadXml(xml);
        var names = new XmlNamespaceManager(document.NameTable);
        names.AddNamespace("t", TaskNamespace);
        XmlNode count = document.SelectSingleNode("/t:Task/t:Settings/t:RestartOnFailure/t:Count", names);
        XmlNode interval = document.SelectSingleNode("/t:Task/t:Settings/t:RestartOnFailure/t:Interval", names);
        if (!Native.SamePath(action[0], command) || action[1] != arguments || !Native.SamePath(action[2], workingDirectory) ||
            count == null || count.InnerText != "3" || interval == null || interval.InnerText != "PT1M" || RunValue(name) != null)
            throw new InvalidOperationException("Per-user model-host scheduled startup verification failed.");
    }

    internal static void Remove(string name)
    {
        DeleteRunValue(name);
        DeleteTask(name);
        if (RunValue(name) != null || TaskXml(name) != null) throw new InvalidOperationException("Per-user model-host startup remains after removal: " + name);
    }

    // Start-CnimeM05UserModelHostScheduledStartup: run the task, then wait for the host's ready line.
    internal static JObject StartAndWait(string name, string hostPath, string stdoutLog, int timeoutMilliseconds)
    {
        dynamic task = FindTask(name);
        if (task == null) throw new InvalidOperationException("Per-user model-host scheduled startup is not registered.");
        int ownedBefore = Hosts.Owned(hostPath).Count;
        bool wasRunning = (int)task.State == StateRunning;
        DateTime startedUtc = DateTime.UtcNow;
        if (!wasRunning) task.Run(null);
        DateTime deadline = startedUtc.AddMilliseconds(timeoutMilliseconds);
        do {
            Thread.Sleep(100);
            List<Process> processes = Hosts.Owned(hostPath);
            task = FindTask(name);
            int state = (int)task.State;
            var log = new FileInfo(stdoutLog);
            string text = log.Exists ? ReadShared(stdoutLog) : "";
            bool current = wasRunning || ownedBefore > 0 || (log.Exists && log.LastWriteTimeUtc >= startedUtc.AddSeconds(-1));
            Match ready = Regex.Match(text, "^ready pipe=.*$", RegexOptions.Multiline);
            if (processes.Count > 0 && state == StateRunning && current && ready.Success) {
                return new JObject {
                    { "started", !wasRunning },
                    { "already_running", wasRunning },
                    { "process_id", processes[0].Id },
                    { "host", hostPath },
                    { "task_state", "Running" },
                    { "stdout", stdoutLog },
                    { "ready_line", ready.Value.TrimEnd('\r') } };
            }
            if (state == StateReady) {
                int result = (int)task.LastTaskResult;
                if (result != 0 && result != HasNotRun && result != StillRunning)
                    throw new InvalidOperationException("Per-user model-host task exited during startup with result " + result + ".");
            }
        } while (DateTime.UtcNow < deadline);
        throw new TimeoutException("Scheduled model host did not become observable within " + timeoutMilliseconds + " ms.");
    }

    static string ReadShared(string path)
    {
        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
        using (var reader = new StreamReader(stream, Encoding.UTF8)) return reader.ReadToEnd();
    }
}

// The user's input-method list, through the same API the Settings app uses (Set-WinUserLanguageList
// before docs/124). Only the TIP is added or removed; the default input method is never chosen.
internal static class UserLanguage
{
    internal const string Tag = "zh-Hans-CN";
    internal const string TipId = "0804:{98CC7BDB-F291-488C-A132-845D403D5DF9}{B960E341-D89C-4189-BA51-DF9BA1B7912F}";
    const string ProfileKey = @"Control Panel\International\User Profile";

    internal static bool TipPresent()
    {
        using (RegistryKey key = Registry.CurrentUser.OpenSubKey(ProfileKey + "\\" + Tag)) {
            if (key == null) return false;
            foreach (string name in key.GetValueNames()) if (String.Equals(name, TipId, StringComparison.OrdinalIgnoreCase)) return true;
            return false;
        }
    }

    static bool LanguagePresent()
    {
        using (RegistryKey key = Registry.CurrentUser.OpenSubKey(ProfileKey)) {
            var languages = key == null ? null : key.GetValue("Languages") as string[];
            return languages != null && Array.Exists(languages, delegate(string tag) { return String.Equals(tag, Tag, StringComparison.OrdinalIgnoreCase); });
        }
    }

    static string Override()
    {
        using (RegistryKey key = Registry.CurrentUser.OpenSubKey(ProfileKey)) {
            object value = key == null ? null : key.GetValue("InputMethodOverride");
            return value == null ? null : value.ToString();
        }
    }

    internal static JObject Set(bool present)
    {
        bool before = TipPresent();
        bool languageBefore = LanguagePresent();
        string overrideBefore = Override();
        if (before != present && !Native.InstallLayoutOrTip(TipId, present ? 0 : Native.InstallLayoutOrTipUninstall))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Windows refused to " + (present ? "add" : "remove") + " the input method in the language list.");
        if (Override() != overrideBefore) {
            // Not expected without ILOT_DEFPROFILE; undo it rather than leave a changed default.
            if (before != present) Native.InstallLayoutOrTip(TipId, present ? Native.InstallLayoutOrTipUninstall : 0);
            throw new InvalidOperationException("Windows changed the default input method override while updating the user language list.");
        }
        bool after = TipPresent();
        if (after != present) throw new InvalidOperationException("Windows did not persist the requested input-method list state.");
        return new JObject {
            { "changed", before != after },
            { "language_added", !languageBefore && LanguagePresent() },
            { "language_tag", Tag },
            { "tip_id", TipId },
            { "tip_present", after },
            { "default_input_method_changed", false } };
    }
}

// Start menu > 当码农想要个输入法 > 设置, through IShellLink rather than a script host.
internal static class Shortcut
{
    [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
    class ShellLink { }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("000214F9-0000-0000-C000-000000000046")]
    interface IShellLinkW
    {
        void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder file, int size, IntPtr data, uint flags);
        void GetIDList(out IntPtr list);
        void SetIDList(IntPtr list);
        void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder name, int size);
        void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string name);
        void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder directory, int size);
        void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string directory);
        void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder arguments, int size);
        void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string arguments);
        void GetHotkey(out short hotkey);
        void SetHotkey(short hotkey);
        void GetShowCmd(out int show);
        void SetShowCmd(int show);
        void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path, int size, out int index);
        void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string path, int index);
        void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string path, int reserved);
        void Resolve(IntPtr window, uint flags);
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string file);
    }

    internal static string Folder { get { return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Programs), "当码农想要个输入法"); } }
    internal static string File_ { get { return Path.Combine(Folder, "设置.lnk"); } }

    internal static void Create(string target, string workingDirectory)
    {
        Directory.CreateDirectory(Folder);
        Write(File_, target, workingDirectory);
    }

    internal static void Write(string file, string target, string workingDirectory)
    {
        var link = (IShellLinkW)new ShellLink();
        try {
            link.SetPath(target);
            link.SetWorkingDirectory(workingDirectory);
            link.SetDescription("输入法设置");
            link.SetIconLocation(target, 0);
            ((IPersistFile)link).Save(file, true);
        }
        finally { Marshal.ReleaseComObject(link); }
    }

    internal static string Target(string file)
    {
        var link = (IShellLinkW)new ShellLink();
        try {
            ((IPersistFile)link).Load(file, 0);
            var target = new StringBuilder(32768);
            link.GetPath(target, target.Capacity, IntPtr.Zero, 0);
            return target.ToString();
        }
        finally { Marshal.ReleaseComObject(link); }
    }

    internal static void Remove()
    {
        if (File.Exists(File_)) File.Delete(File_);
        if (Directory.Exists(Folder) && Directory.GetFileSystemEntries(Folder).Length == 0) Directory.Delete(Folder);
    }
}

// Per-user data directory under %LOCALAPPDATA%\MaNongIme.
internal static class UserData
{
    internal static string LocalAppData { get { return Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData); } }
    internal static string Directory_ { get { return Path.Combine(LocalAppData, "MaNongIme"); } }
}

// Get-CnimeM05LoadedTipHostScan: applications in this session that still hold an older TIP.
internal static class TipScan
{
    internal static JObject Scan(string expectedDll)
    {
        int session = Process.GetCurrentProcess().SessionId;
        var current = new List<object>();
        var stale = new List<object>();
        int scanned = 0;
        int errors = 0;
        foreach (Process process in Process.GetProcesses()) {
            if (!Hosts.InThisSession(process)) continue;
            scanned++;
            try {
                foreach (ProcessModule module in process.Modules) {
                    string name = module.ModuleName;
                    if (!String.Equals(name, "ime_tip_windows.dll", StringComparison.OrdinalIgnoreCase) &&
                        !String.Equals(name, "MaNongImeTip.dll", StringComparison.OrdinalIgnoreCase)) continue;
                    var entry = new JObject { { "process_name", process.ProcessName }, { "process_id", process.Id }, { "loaded_dll", module.FileName } };
                    (Native.SamePath(module.FileName, expectedDll) ? current : stale).Add(entry);
                }
            }
            catch (Win32Exception) { errors++; }
            catch (InvalidOperationException) { errors++; }
        }
        return new JObject {
            { "expected_dll", expectedDll },
            { "session_id", session },
            { "scanned_process_count", scanned },
            { "current_hosts", current },
            { "stale_hosts", stale },
            { "restart_required", stale.Count > 0 },
            { "scan_error_count", errors } };
    }

    internal static List<string> StaleNames(JObject scan)
    {
        var names = new List<string>();
        foreach (KeyValuePair<string, object> field in scan.Fields) {
            if (field.Key != "stale_hosts") continue;
            foreach (object host in (List<object>)field.Value) {
                foreach (KeyValuePair<string, object> value in ((JObject)host).Fields)
                    if (value.Key == "process_name" && !names.Contains((string)value.Value)) names.Add((string)value.Value);
            }
        }
        return names;
    }
}
