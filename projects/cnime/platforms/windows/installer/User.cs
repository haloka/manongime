using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.Net;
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

    // Processes in this session running exactly this executable: the supervisor and its worker.
    internal static List<Process> Owned(string hostPath)
    {
        var owned = new List<Process>();
        if (String.IsNullOrEmpty(hostPath)) return owned;
        foreach (string name in Names) {
            foreach (Process process in Process.GetProcessesByName(name)) {
                bool keep = false;
                try {
                    if (InThisSession(process) && Native.SamePath(Native.ProcessPath(process.Id), hostPath)) {
                        owned.Add(process);
                        keep = true;
                    }
                }
                finally {
                    if (!keep) process.Dispose();
                }
            }
        }
        return owned;
    }

    internal static int OwnedCount(string hostPath)
    {
        List<Process> processes = Owned(hostPath);
        try { return processes.Count; }
        finally { DisposeAll(processes); }
    }

    internal static void DisposeAll(IEnumerable<Process> processes)
    {
        if (processes == null) return;
        foreach (Process process in processes) {
            try { process.Dispose(); }
            catch (Exception) { }
        }
    }

    internal static int SameSessionCount()
    {
        int count = 0;
        foreach (string name in Names) {
            foreach (Process process in Process.GetProcessesByName(name)) {
                try { if (InThisSession(process)) count++; }
                finally { process.Dispose(); }
            }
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
        bool running = OwnedCount(hostPath) > 0 || SameSessionCount() > 0;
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
            if (!IsRunning(serverPid) && OwnedCount(hostPath) == 0 && SameSessionCount() == 0)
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
        int ownedBefore = Hosts.OwnedCount(hostPath);
        bool wasRunning = (int)task.State == StateRunning;
        DateTime startedUtc = DateTime.UtcNow;
        if (!wasRunning) task.Run(null);
        DateTime deadline = startedUtc.AddMilliseconds(timeoutMilliseconds);
        do {
            Thread.Sleep(100);
            List<Process> processes = Hosts.Owned(hostPath);
            try {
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
            }
            finally { Hosts.DisposeAll(processes); }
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

internal enum InstallerSizePreset
{
    KeepExisting = 0,
    Compact = 1,
    Standard = 2,
    Large = 3
}

internal enum InstallerFontChoice
{
    KeepExisting = 0,
    LxgwWenKai = 1,
    SourceHanSans = 2,
    SystemYaHei = 3
}

internal enum InstallerFontFailureAction
{
    Retry = 0,
    FallbackSystemYaHei = 1,
    Cancel = 2
}

internal sealed class InstallerUserChoice
{
    internal int Orientation = 0;
    internal InstallerSizePreset SizePreset = InstallerSizePreset.Standard;
    internal InstallerFontChoice FontChoice = InstallerFontChoice.LxgwWenKai;
    internal string ResolvedFontFamily = null;
    internal Func<string, string, InstallerFontFailureAction> OnFontDownloadFailure = null;
}

internal sealed class ExistingUserAppearance
{
    internal bool Exists = false;
    internal int Orientation = 0;
    internal int UiScale = 100;
    internal int HeaderHeight = 48;
    internal int PreeditSize = 20;
    internal int CandidateSize = 18;
    internal int RowHeight = 38;
    internal string Font = UserPreferences.DefaultFontFamily;
    internal int FontGeneration = 0;
}

// Reads and writes preferences.appearance in %LOCALAPPDATA%\MaNongIme\input-config.json strictly matching InputConfigStore schema.
internal static class UserPreferences
{
    internal const string DefaultFontFamily = "LXGW WenKai";
    internal const string SourceHanSansFontFamily = "Source Han Sans SC";
    internal const string LegacyDefaultFontFamily = "Microsoft YaHei UI";
    internal const int CurrentFontGeneration = 1;
    internal static string DefaultConfigPath { get { return Path.Combine(UserData.Directory_, "input-config.json"); } }

    internal static string TargetFontFamilyFor(InstallerUserChoice choice)
    {
        if (choice == null) return DefaultFontFamily;
        if (!String.IsNullOrEmpty(choice.ResolvedFontFamily)) return choice.ResolvedFontFamily;
        if (choice.FontChoice == InstallerFontChoice.SourceHanSans) return SourceHanSansFontFamily;
        if (choice.FontChoice == InstallerFontChoice.SystemYaHei) return LegacyDefaultFontFamily;
        return DefaultFontFamily;
    }

    internal static Machine.DownloadableFontSpec SpecForFontChoice(InstallerFontChoice fontChoice)
    {
        if (fontChoice == InstallerFontChoice.LxgwWenKai) return Machine.FindDownloadableFont("lxgw-wenkai");
        if (fontChoice == InstallerFontChoice.SourceHanSans) return Machine.FindDownloadableFont("source-han-sans");
        return null;
    }

    internal static string DetectInstalledFontFamily(Machine.DownloadableFontSpec spec)
    {
        if (spec == null) return null;
        try {
            string sysFont = Machine.SystemFontPathFor(spec);
            if (File.Exists(sysFont)) return spec.FamilyName;
            string userFonts = Path.Combine(UserData.LocalAppData, "Microsoft", "Windows", "Fonts", spec.FileName);
            if (File.Exists(userFonts)) return spec.FamilyName;
        }
        catch (Exception) { }

        try {
            using (var col = new InstalledFontCollection()) {
                foreach (var fam in col.Families) {
                    if (String.Equals(fam.Name, spec.FamilyName, StringComparison.OrdinalIgnoreCase)) {
                        return spec.FamilyName;
                    }
                }
                foreach (var fam in col.Families) {
                    foreach (string alias in spec.Aliases) {
                        if (String.Equals(fam.Name, alias, StringComparison.OrdinalIgnoreCase)) {
                            if (String.Equals(spec.Id, "source-han-sans", StringComparison.OrdinalIgnoreCase) &&
                                (String.Equals(fam.Name, "Source Han Sans CN", StringComparison.OrdinalIgnoreCase) ||
                                 String.Equals(fam.Name, "思源黑体 CN", StringComparison.OrdinalIgnoreCase))) {
                                return "Source Han Sans CN";
                            }
                            return spec.FamilyName;
                        }
                    }
                }
            }
        }
        catch (Exception) { }
        return null;
    }

    internal const SecurityProtocolType Tls13SecurityProtocol = (SecurityProtocolType)12288;

    internal static void ConfigureTls13Only()
    {
        ServicePointManager.SecurityProtocol = Tls13SecurityProtocol;
    }

    internal static void DownloadFontWithFallback(Machine.DownloadableFontSpec spec, string destinationPath, Action<string> progress)
    {
        if (spec == null) throw new ArgumentNullException("spec");
        if (String.IsNullOrEmpty(destinationPath)) throw new ArgumentNullException("destinationPath");
        string dir = Path.GetDirectoryName(destinationPath);
        if (!String.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);

        ConfigureTls13Only();

        var errors = new List<string>();
        string partPath = destinationPath + ".part";
        string totalMb = (spec.Bytes / 1048576.0).ToString("0.0", CultureInfo.InvariantCulture);

        foreach (string url in spec.Urls) {
            if (String.IsNullOrEmpty(url)) continue;
            try {
                if (File.Exists(partPath)) File.Delete(partPath);
                if (progress != null) progress("正在下载" + spec.DisplayName + "字体（0.0 / " + totalMb + " MB）…");
                var request = (HttpWebRequest)WebRequest.Create(url);
                request.UserAgent = "MaNongIme-Setup/1.0";
                request.AllowAutoRedirect = true;
                request.Timeout = 20000;
                request.ReadWriteTimeout = 30000;
                request.Proxy = WebRequest.DefaultWebProxy;
                if (request.Proxy != null) request.Proxy.Credentials = CredentialCache.DefaultCredentials;

                using (var response = (HttpWebResponse)request.GetResponse())
                using (Stream input = response.GetResponseStream()) {
                    if (input == null) throw new IOException("Empty HTTP response stream.");
                    using (var output = new FileStream(partPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536)) {
                        byte[] buffer = new byte[65536];
                        long totalRead = 0;
                        var watch = Stopwatch.StartNew();
                        int read;
                        while ((read = input.Read(buffer, 0, buffer.Length)) > 0) {
                            totalRead += read;
                            if (totalRead > spec.Bytes)
                                throw new InvalidDataException("Downloaded font exceeds expected byte count.");
                            output.Write(buffer, 0, read);
                            if (progress != null && watch.ElapsedMilliseconds >= 250) {
                                watch.Restart();
                                string doneMb = (totalRead / 1048576.0).ToString("0.0", CultureInfo.InvariantCulture);
                                progress("正在下载" + spec.DisplayName + "字体（" + doneMb + " / " + totalMb + " MB）…");
                            }
                        }
                    }
                }

                if (progress != null) progress("正在校验" + spec.DisplayName + "字体签名与完整性…");
                Machine.VerifyDownloadedFontFile(spec, partPath);
                if (File.Exists(destinationPath)) File.Delete(destinationPath);
                File.Move(partPath, destinationPath);
                Log.Write("Downloaded and verified {0} from {1}", spec.FileName, url);
                return;
            }
            catch (Exception error) {
                Log.Write("Font download attempt failed ({0}): {1}", url, error.Message);
                errors.Add(error.Message);
                try {
                    if (File.Exists(partPath)) File.Delete(partPath);
                }
                catch (IOException) { }
            }
        }

        throw new IOException("无法下载" + spec.DisplayName + "字体：" + String.Join("；", errors.ToArray()));
    }

    internal static ExistingUserAppearance Inspect(string configPath)
    {
        var info = new ExistingUserAppearance();
        try {
            if (String.IsNullOrEmpty(configPath) || !File.Exists(configPath)) return info;
            Dictionary<string, object> doc = Json.ReadObject(configPath);
            if (!IsValidDocument(doc)) return info;
            Dictionary<string, object> prefs = Json.Obj(doc, "preferences");
            if (prefs == null) {
                string savedPath = Path.ChangeExtension(configPath, "saved-preferences.json");
                if (File.Exists(savedPath)) {
                    Dictionary<string, object> savedDoc = Json.ReadObject(savedPath);
                    if (IsValidDocument(savedDoc)) prefs = Json.Obj(savedDoc, "preferences");
                }
            }
            info.Exists = true;
            Dictionary<string, object> app = Json.Obj(prefs, "appearance");
            if (app == null) return info;
            bool diagnostics = FieldBool(app, "diagnostics", false);
            info.Orientation = (FieldInt(app, "orientation", 0) == 1 && !diagnostics) ? 1 : 0;
            info.UiScale = Clamp(FieldInt(app, "ui_scale", 100), 75, 200);
            info.HeaderHeight = Clamp(FieldInt(app, "header_height", 48), 24, 64);
            info.PreeditSize = Clamp(FieldInt(app, "preedit_size", 20), 11, 32);
            info.CandidateSize = Clamp(FieldInt(app, "candidate_size", 18), 11, 32);
            info.RowHeight = Clamp(FieldInt(app, "row_height", 38), 22, 64);
            string font = Json.Str(app, "font");
            info.FontGeneration = FieldInt(app, "font_generation", 0);
            if (!String.IsNullOrEmpty(font)) {
                info.Font = (info.FontGeneration == 0 && String.Equals(font, LegacyDefaultFontFamily, StringComparison.Ordinal))
                    ? DefaultFontFamily
                    : font;
            }
            return info;
        }
        catch (Exception) {
            return new ExistingUserAppearance();
        }
    }

    internal static JObject Apply(string configPath, InstallerUserChoice choice)
    {
        if (choice == null)
            return new JObject { { "changed", false }, { "reason", "unattended-default" } };
        if (String.IsNullOrEmpty(configPath))
            throw new ArgumentException("Configuration path must not be empty.");

        int orientation = choice.Orientation == 1 ? 1 : 0;
        Dictionary<string, object> doc = null;
        if (File.Exists(configPath)) {
            try {
                Dictionary<string, object> loaded = Json.ReadObject(configPath);
                if (IsValidDocument(loaded)) doc = loaded;
            }
            catch (Exception error) {
                Log.Write("Could not read existing {0}; reseeding appearance preferences: {1}", configPath, error.Message);
            }
        }

        string dir = Path.GetDirectoryName(configPath);
        if (!String.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);

        if (doc != null) {
            Dictionary<string, object> prefs = Json.Obj(doc, "preferences");
            bool prefsAttachedFromSidecar = false;
            long savedRev = 0L;
            if (prefs == null) {
                string savedPath = Path.ChangeExtension(configPath, "saved-preferences.json");
                if (File.Exists(savedPath)) {
                    try {
                        Dictionary<string, object> savedDoc = Json.ReadObject(savedPath);
                        if (IsValidDocument(savedDoc)) {
                            prefs = Json.Obj(savedDoc, "preferences");
                            if (prefs != null) {
                                doc["preferences"] = prefs;
                                savedRev = FieldLong(savedDoc, "revision", 0L);
                                prefsAttachedFromSidecar = true;
                            }
                        }
                    }
                    catch (Exception) { }
                }
            }
            if (prefs == null) {
                prefs = new Dictionary<string, object>();
                doc["preferences"] = prefs;
            }
            Dictionary<string, object> app = Json.Obj(prefs, "appearance");
            if (app == null) {
                app = new Dictionary<string, object>();
                app["theme"] = ReadLegacyRegistryTheme();
                prefs["appearance"] = app;
            }
            int oldOrientation = FieldInt(app, "orientation", 0);
            bool oldDiagnostics = FieldBool(app, "diagnostics", false);
            int oldEffectiveOrientation = (oldOrientation == 1 && !oldDiagnostics) ? 1 : 0;
            bool clearDiagnostics = orientation == 1 && oldDiagnostics;
            string oldFont = Json.Str(app, "font") ?? "";
            bool migrateFont = FieldInt(app, "font_generation", 0) == 0;
            bool keepFont = choice.FontChoice == InstallerFontChoice.KeepExisting;
            string explicitFont = keepFont ? null : TargetFontFamilyFor(choice);
            bool fontNeedsWrite = keepFont
                ? migrateFont
                : !String.Equals(oldFont, explicitFont, StringComparison.Ordinal) || migrateFont;
            if (!prefsAttachedFromSidecar && !fontNeedsWrite && !clearDiagnostics && oldEffectiveOrientation == orientation && choice.SizePreset == InstallerSizePreset.KeepExisting) {
                return new JObject {
                    { "changed", false },
                    { "reason", "kept-existing" },
                    { "orientation", orientation }
                };
            }
            bool fontMigrated = false;
            if (keepFont) {
                if (migrateFont) {
                    if (String.IsNullOrEmpty(oldFont) ||
                        String.Equals(oldFont, LegacyDefaultFontFamily, StringComparison.Ordinal)) {
                        app["font"] = DefaultFontFamily;
                        fontMigrated = true;
                    }
                    app["font_generation"] = CurrentFontGeneration;
                }
            }
            else {
                app["font"] = explicitFont;
                app["font_generation"] = CurrentFontGeneration;
                fontMigrated = !String.Equals(oldFont, explicitFont, StringComparison.Ordinal);
            }
            app["orientation"] = orientation;
            if (clearDiagnostics) app["diagnostics"] = false;
            if (choice.SizePreset != InstallerSizePreset.KeepExisting) ApplySizeMetrics(app, choice.SizePreset);
            long rev = Math.Max(FieldLong(doc, "revision", 1L), savedRev);
            doc["revision"] = Math.Max(1L, rev) + 1L;
            Json.WriteAtomically(configPath, doc);
            return new JObject {
                { "changed", true },
                { "mode", "merged" },
                { "orientation", orientation },
                { "diagnostics_cleared", clearDiagnostics },
                { "size_preset", choice.SizePreset.ToString() },
                { "font", Json.Str(app, "font") },
                { "font_migrated", fontMigrated }
            };
        }

        InstallerSizePreset preset = choice.SizePreset == InstallerSizePreset.KeepExisting
            ? InstallerSizePreset.Standard
            : choice.SizePreset;
        string seededFont = TargetFontFamilyFor(choice);
        var seedApp = new Dictionary<string, object>();
        seedApp["theme"] = ReadLegacyRegistryTheme();
        seedApp["orientation"] = orientation;
        seedApp["font"] = seededFont;
        seedApp["font_generation"] = CurrentFontGeneration;
        ApplySizeMetrics(seedApp, preset);
        var fresh = new JObject {
            { "schema_version", 1 },
            { "revision", 2 },
            { "chinese_mode", true },
            { "full_width_punctuation", true },
            { "shift_toggle", true },
            { "traditional", false },
            { "preferences", new JObject { { "appearance", seedApp } } }
        };
        Json.WriteAtomically(configPath, fresh);
        return new JObject {
            { "changed", true },
            { "mode", "seeded" },
            { "orientation", orientation },
            { "size_preset", preset.ToString() },
            { "font", seededFont }
        };
    }

    static bool IsValidDocument(Dictionary<string, object> doc)
    {
        return doc != null && FieldLong(doc, "schema_version", 0L) == 1L && FieldLong(doc, "revision", 0L) >= 1L;
    }

    static void ApplySizeMetrics(IDictionary<string, object> app, InstallerSizePreset preset)
    {
        if (preset == InstallerSizePreset.Compact) {
            app["ui_scale"] = 85;
            if (app.ContainsKey("high_dpi_ui_scale")) app["high_dpi_ui_scale"] = 0;
            app["header_height"] = 30;
            app["preedit_size"] = 14;
            app["candidate_size"] = 14;
            app["row_height"] = 28;
            app["page_size"] = 5;
        }
        else if (preset == InstallerSizePreset.Large) {
            app["ui_scale"] = 110;
            if (app.ContainsKey("high_dpi_ui_scale")) app["high_dpi_ui_scale"] = 0;
            app["header_height"] = 52;
            app["preedit_size"] = 22;
            app["candidate_size"] = 20;
            app["row_height"] = 44;
            app["page_size"] = 7;
        }
        else if (preset == InstallerSizePreset.Standard) {
            app["ui_scale"] = 100;
            if (app.ContainsKey("high_dpi_ui_scale")) app["high_dpi_ui_scale"] = 0;
            app["header_height"] = 48;
            app["preedit_size"] = 20;
            app["candidate_size"] = 18;
            app["row_height"] = 38;
            app["page_size"] = 5;
        }
    }

    static int ReadLegacyRegistryTheme()
    {
        try {
            using (RegistryKey key = Registry.CurrentUser.OpenSubKey(@"Software\MaNongIme\Appearance")) {
                if (key == null) return 0;
                object raw = key.GetValue("StatusBarTheme");
                if (raw == null) return 0;
                int theme = Convert.ToInt32(raw, CultureInfo.InvariantCulture);
                return theme >= 0 && theme <= 2 ? theme : 0;
            }
        }
        catch (Exception) {
            return 0;
        }
    }

    static bool FieldBool(IDictionary<string, object> map, string key, bool fallback)
    {
        object field = Json.Field(map, key);
        if (field == null) return fallback;
        if (field is bool) return (bool)field;
        try { return Convert.ToBoolean(field, CultureInfo.InvariantCulture); }
        catch (Exception) { return fallback; }
    }

    static int FieldInt(IDictionary<string, object> map, string key, int fallback)
    {
        object field = Json.Field(map, key);
        if (field == null) return fallback;
        try { return Convert.ToInt32(field, CultureInfo.InvariantCulture); }
        catch (Exception) { return fallback; }
    }

    static long FieldLong(IDictionary<string, object> map, string key, long fallback)
    {
        object field = Json.Field(map, key);
        if (field == null) return fallback;
        try { return Convert.ToInt64(field, CultureInfo.InvariantCulture); }
        catch (Exception) { return fallback; }
    }

    static int Clamp(int value, int min, int max)
    {
        return value < min ? min : (value > max ? max : value);
    }
}

// Get-CnimeM05LoadedTipHostScan: applications in this session that still hold an older TIP.
internal static class TipScan
{
    static readonly HashSet<string> ShellProcessNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase) {
        "explorer",
        "SearchHost",
        "StartMenuExperienceHost",
        "ShellExperienceHost",
        "TextInputHost",
        "ApplicationFrameHost",
        "RuntimeBroker",
        "SystemSettings",
        "Widgets",
        "WidgetService",
        "LockApp",
        "sihost",
        "taskhostw",
        "ctfmon",
        "chsime",
        "ShellHost",
        "CrossDeviceResume"
    };

    internal static bool IsShellOrSystemHost(string processName)
    {
        if (String.IsNullOrEmpty(processName)) return false;
        string trimmed = Path.GetFileNameWithoutExtension(processName);
        return ShellProcessNames.Contains(trimmed);
    }

    internal static JObject Scan(string expectedDll)
    {
        string expectedSha256 = null;
        if (!String.IsNullOrEmpty(expectedDll) && File.Exists(expectedDll)) {
            try { expectedSha256 = Native.Sha256(expectedDll); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        return Scan(expectedDll, expectedSha256);
    }

    internal static JObject Scan(string expectedDll, string expectedSha256)
    {
        int session = Process.GetCurrentProcess().SessionId;
        var current = new List<object>();
        var stale = new List<object>();
        var staleUserApps = new List<string>();
        var staleShellHosts = new List<string>();
        var staleUserDllPaths = new List<string>();
        var staleUserPids = new List<int>();
        var hashByPath = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        int scanned = 0;
        int errors = 0;
        foreach (Process process in Process.GetProcesses()) {
            try {
                if (!Hosts.InThisSession(process)) continue;
                scanned++;
                foreach (ProcessModule module in process.Modules) {
                    string name = module.ModuleName;
                    if (!String.Equals(name, "ime_tip_windows.dll", StringComparison.OrdinalIgnoreCase) &&
                        !String.Equals(name, "MaNongImeTip.dll", StringComparison.OrdinalIgnoreCase)) continue;
                    string modulePath = module.FileName;
                    string moduleSha = CachedSha256(modulePath, hashByPath);
                    bool isCurrent = Native.SamePath(modulePath, expectedDll) ||
                        (!String.IsNullOrEmpty(expectedSha256) && !String.IsNullOrEmpty(moduleSha) &&
                         String.Equals(moduleSha, expectedSha256, StringComparison.OrdinalIgnoreCase));
                    bool isShell = !isCurrent && IsShellOrSystemHost(process.ProcessName);
                    var entry = new JObject {
                        { "process_name", process.ProcessName },
                        { "process_id", process.Id },
                        { "loaded_dll", modulePath },
                        { "sha256", moduleSha },
                        { "is_shell", isShell }
                    };
                    (isCurrent ? current : stale).Add(entry);
                    if (!isCurrent) {
                        if (isShell) {
                            if (!ContainsIgnoreCase(staleShellHosts, process.ProcessName)) staleShellHosts.Add(process.ProcessName);
                        }
                        else {
                            if (!ContainsIgnoreCase(staleUserApps, process.ProcessName)) staleUserApps.Add(process.ProcessName);
                            if (!String.IsNullOrEmpty(modulePath) && !ContainsIgnoreCase(staleUserDllPaths, modulePath))
                                staleUserDllPaths.Add(modulePath);
                            if (!staleUserPids.Contains(process.Id)) staleUserPids.Add(process.Id);
                        }
                    }
                }
            }
            catch (Win32Exception) { errors++; }
            catch (InvalidOperationException) { errors++; }
            finally { process.Dispose(); }
        }
        if (staleUserApps.Count > 0) {
            CollectTrashDllPaths(expectedDll, staleUserDllPaths);
        }
        return new JObject {
            { "expected_dll", expectedDll },
            { "expected_sha256", expectedSha256 },
            { "session_id", session },
            { "scanned_process_count", scanned },
            { "current_hosts", current },
            { "stale_hosts", stale },
            { "stale_user_apps", staleUserApps },
            { "stale_shell_hosts", staleShellHosts },
            { "stale_dll_paths", staleUserDllPaths },
            { "stale_user_pids", staleUserPids },
            { "restart_required", stale.Count > 0 },
            { "scan_error_count", errors } };
    }

    static void CollectTrashDllPaths(string expectedDll, List<string> target)
    {
        string scanRoot = null;
        if (!String.IsNullOrEmpty(expectedDll)) {
            string tipParent = Path.GetDirectoryName(expectedDll);
            DirectoryInfo gp = String.IsNullOrEmpty(tipParent) ? null : Directory.GetParent(tipParent);
            if (gp != null && gp.Parent != null) scanRoot = gp.Parent.FullName;
        }
        foreach (string candidateRoot in new[] { scanRoot, Machine.InstallRoot }) {
            if (String.IsNullOrEmpty(candidateRoot)) continue;
            string trashDir = Path.Combine(candidateRoot, Machine.TrashDirName);
            if (!Directory.Exists(trashDir)) continue;
            try {
                foreach (string trashedDll in Directory.GetFiles(trashDir, "*.dll", SearchOption.AllDirectories)) {
                    if (!ContainsIgnoreCase(target, trashedDll)) target.Add(trashedDll);
                }
            }
            catch (Exception) { }
        }
    }

    static string CachedSha256(string path, Dictionary<string, string> cache)
    {
        if (String.IsNullOrEmpty(path)) return null;
        string existing;
        if (cache.TryGetValue(path, out existing)) return existing;
        string computed = null;
        try {
            if (File.Exists(path)) computed = Native.Sha256(path);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        cache[path] = computed;
        return computed;
    }

    static bool ContainsIgnoreCase(List<string> items, string value)
    {
        foreach (string item in items) {
            if (String.Equals(item, value, StringComparison.OrdinalIgnoreCase)) return true;
        }
        return false;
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

    internal static List<string> StaleUserAppNames(JObject scan)
    {
        return ReadStringListField(scan, "stale_user_apps");
    }

    internal static List<string> StaleShellHostNames(JObject scan)
    {
        return ReadStringListField(scan, "stale_shell_hosts");
    }

    internal static List<string> StaleDllPaths(JObject scan)
    {
        return ReadStringListField(scan, "stale_dll_paths");
    }

    internal static List<int> StaleUserPids(JObject scan)
    {
        var list = new List<int>();
        if (scan == null) return list;
        foreach (KeyValuePair<string, object> field in scan.Fields) {
            if (field.Key != "stale_user_pids") continue;
            var values = field.Value as List<int>;
            if (values != null) list.AddRange(values);
        }
        return list;
    }

    static List<string> ReadStringListField(JObject obj, string fieldName)
    {
        var list = new List<string>();
        if (obj == null) return list;
        foreach (KeyValuePair<string, object> field in obj.Fields) {
            if (field.Key != fieldName) continue;
            var values = field.Value as List<string>;
            if (values != null) list.AddRange(values);
        }
        return list;
    }
}

// Gracefully closes and restarts non-shell desktop applications holding older TIP DLLs
// via Windows Restart Manager. Explorer and system services are explicitly excluded.
internal static class AppRestarter
{
    const int RmUnknownApp = 0;
    const int RmMainWindow = 1;
    const int RmOtherWindow = 2;
    const int RmService = 3;
    const int RmExplorer = 4;
    const int RmConsole = 5;
    const int RmCritical = 1000;
    const uint ErrorSuccess = 0;
    const uint ErrorMoreData = 234;

    [StructLayout(LayoutKind.Sequential)]
    struct RM_UNIQUE_PROCESS
    {
        internal int dwProcessId;
        internal System.Runtime.InteropServices.ComTypes.FILETIME ProcessStartTime;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct RM_PROCESS_INFO
    {
        internal RM_UNIQUE_PROCESS Process;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        internal string strAppName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)]
        internal string strServiceShortName;
        internal int ApplicationType;
        internal uint AppStatus;
        internal uint TSSessionId;
        [MarshalAs(UnmanagedType.Bool)]
        internal bool bRestartable;
    }

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    static extern uint RmStartSession(out uint pSessionHandle, int dwSessionFlags, StringBuilder strSessionKey);

    [DllImport("rstrtmgr.dll")]
    static extern uint RmEndSession(uint dwSessionHandle);

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    static extern uint RmRegisterResources(
        uint dwSessionHandle,
        uint nFiles,
        string[] rgsFilenames,
        uint nApplications,
        RM_UNIQUE_PROCESS[] rgApplications,
        uint nServices,
        string[] rgsServiceNames);

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    static extern uint RmGetList(
        uint dwSessionHandle,
        out uint pnProcInfoNeeded,
        ref uint pnProcInfo,
        [In, Out] RM_PROCESS_INFO[] rgAffectedApps,
        out uint lpdwRebootReasons);

    [DllImport("rstrtmgr.dll")]
    static extern uint RmShutdown(uint dwSessionHandle, uint lActionFlags, IntPtr fnStatus);

    [DllImport("rstrtmgr.dll")]
    static extern uint RmRestart(uint dwSessionHandle, int dwRestartFlags, IntPtr fnStatus);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetProcessTimes(
        IntPtr hProcess,
        out System.Runtime.InteropServices.ComTypes.FILETIME lpCreationTime,
        out System.Runtime.InteropServices.ComTypes.FILETIME lpExitTime,
        out System.Runtime.InteropServices.ComTypes.FILETIME lpKernelTime,
        out System.Runtime.InteropServices.ComTypes.FILETIME lpUserTime);

    internal static JObject RestartUserAppsHoldingFiles(IList<string> staleDllPaths, out string userMessage)
    {
        return RestartUserAppsHoldingFiles(staleDllPaths, null, out userMessage);
    }

    internal static JObject RestartUserAppsHoldingFiles(IList<string> staleDllPaths, IList<int> staleUserPids, out string userMessage)
    {
        var files = new List<string>();
        if (staleDllPaths != null) {
            foreach (string path in staleDllPaths) {
                if (!String.IsNullOrEmpty(path) && File.Exists(path) && !files.Contains(path)) files.Add(path);
            }
        }
        string machineTrash = Path.Combine(Machine.InstallRoot, Machine.TrashDirName);
        if (Directory.Exists(machineTrash)) {
            try {
                foreach (string trashed in Directory.GetFiles(machineTrash, "*.dll", SearchOption.AllDirectories)) {
                    if (!files.Contains(trashed)) files.Add(trashed);
                }
            }
            catch (Exception) { }
        }

        int currentPid = Process.GetCurrentProcess().Id;
        uint currentSession = (uint)Process.GetCurrentProcess().SessionId;
        var targets = new List<RM_UNIQUE_PROCESS>();
        var targetNames = new List<string>();
        var seenPids = new HashSet<int>();
        if (files.Count > 0) {
            uint discoverySession = 0;
            bool discoveryOpen = false;
            try {
                var key = new StringBuilder(64);
                uint startErr = RmStartSession(out discoverySession, 0, key);
                if (startErr != ErrorSuccess) throw new Win32Exception((int)startErr, "RmStartSession failed.");
                discoveryOpen = true;
                uint regErr = RmRegisterResources(discoverySession, (uint)files.Count, files.ToArray(), 0, null, 0, null);
                if (regErr != ErrorSuccess) throw new Win32Exception((int)regErr, "RmRegisterResources failed.");

                uint needed = 0;
                uint count = 0;
                uint rebootReasons = 0;
                uint listErr = RmGetList(discoverySession, out needed, ref count, null, out rebootReasons);
                if (listErr == ErrorMoreData && needed > 0) {
                    var apps = new RM_PROCESS_INFO[needed];
                    count = needed;
                    listErr = RmGetList(discoverySession, out needed, ref count, apps, out rebootReasons);
                    if (listErr == ErrorSuccess) {
                        for (int i = 0; i < (int)count; i++) {
                            RM_PROCESS_INFO info = apps[i];
                            if (info.TSSessionId != currentSession) continue;
                            if (info.Process.dwProcessId == currentPid) continue;
                            if (info.ApplicationType == RmExplorer || info.ApplicationType == RmCritical || info.ApplicationType == RmService)
                                continue;
                            string procName = null;
                            try {
                                using (Process p = Process.GetProcessById(info.Process.dwProcessId)) {
                                    procName = p.ProcessName;
                                }
                            }
                            catch (Exception) { continue; }
                            if (TipScan.IsShellOrSystemHost(procName)) continue;
                            if (seenPids.Add(info.Process.dwProcessId)) targets.Add(info.Process);
                            string label = String.IsNullOrWhiteSpace(info.strAppName) ? procName : info.strAppName;
                            if (!targetNames.Contains(label)) targetNames.Add(label);
                        }
                    }
                }
                else if (listErr != ErrorSuccess) {
                    throw new Win32Exception((int)listErr, "RmGetList failed.");
                }
            }
            finally {
                if (discoveryOpen) RmEndSession(discoverySession);
            }
        }

        if (staleUserPids != null && staleUserPids.Count > 0) {
            Dictionary<string, object> state = Json.ReadObject(Path.Combine(Machine.InstallRoot, Machine.StateName));
            string currentDll = Json.Str(state, "current_dll");
            string currentSha256 = Json.Str(state, "current_sha256");
            foreach (int pid in staleUserPids) {
                if (pid == currentPid || seenPids.Contains(pid)) continue;
                try {
                    using (Process p = Process.GetProcessById(pid)) {
                        if (p.SessionId != (int)currentSession || TipScan.IsShellOrSystemHost(p.ProcessName)) continue;
                        bool stillHoldsStaleTip = false;
                        foreach (ProcessModule module in p.Modules) {
                            string name = module.ModuleName;
                            if (!String.Equals(name, "ime_tip_windows.dll", StringComparison.OrdinalIgnoreCase) &&
                                !String.Equals(name, "MaNongImeTip.dll", StringComparison.OrdinalIgnoreCase)) continue;
                            if (!String.IsNullOrEmpty(currentDll) && Native.SamePath(module.FileName, currentDll)) continue;
                            if (!String.IsNullOrEmpty(currentSha256) && File.Exists(module.FileName)) {
                                try {
                                    if (String.Equals(Native.Sha256(module.FileName), currentSha256, StringComparison.OrdinalIgnoreCase)) continue;
                                }
                                catch (Exception) { }
                            }
                            stillHoldsStaleTip = true;
                            break;
                        }
                        if (!stillHoldsStaleTip) continue;
                        System.Runtime.InteropServices.ComTypes.FILETIME cTime, eTime, kTime, uTime;
                        if (!GetProcessTimes(p.Handle, out cTime, out eTime, out kTime, out uTime)) continue;
                        if (seenPids.Add(pid)) {
                            targets.Add(new RM_UNIQUE_PROCESS { dwProcessId = pid, ProcessStartTime = cTime });
                            if (!targetNames.Contains(p.ProcessName)) targetNames.Add(p.ProcessName);
                        }
                    }
                }
                catch (Exception) { }
            }
        }

        if (targets.Count == 0) {
            userMessage = "需要手动关闭或仅系统外壳仍在占用，未触发自动重启。";
            return new JObject { { "restarted", false }, { "reason", "no-eligible-user-apps" } };
        }

        uint actionSession = 0;
        bool actionOpen = false;
        try {
            var key = new StringBuilder(64);
            uint startErr = RmStartSession(out actionSession, 0, key);
            if (startErr != ErrorSuccess) throw new Win32Exception((int)startErr, "RmStartSession (action) failed.");
            actionOpen = true;
            RM_UNIQUE_PROCESS[] uniqueProcs = targets.ToArray();
            uint regErr = RmRegisterResources(actionSession, 0, null, (uint)uniqueProcs.Length, uniqueProcs, 0, null);
            if (regErr != ErrorSuccess) throw new Win32Exception((int)regErr, "RmRegisterResources (apps) failed.");

            // Never pass RmForceShutdown (1): allow apps with unsaved documents to prompt or decline safely.
            uint shutErr = RmShutdown(actionSession, 0, IntPtr.Zero);
            if (shutErr != ErrorSuccess) {
                userMessage = "部分应用未能自动关闭（可能有未保存内容），请手动保存并重开：" + String.Join("、", targetNames.ToArray()) + "。";
                return new JObject { { "restarted", false }, { "shutdown_error", shutErr }, { "apps", targetNames } };
            }
            uint restErr = RmRestart(actionSession, 0, IntPtr.Zero);
            userMessage = restErr == ErrorSuccess
                ? "已优雅重启并恢复：" + String.Join("、", targetNames.ToArray()) + "。"
                : "已关闭旧版应用（恢复状态码 " + restErr + "），可正常使用新版输入法。";
            return new JObject { { "restarted", true }, { "restart_code", restErr }, { "apps", targetNames } };
        }
        finally {
            if (actionOpen) RmEndSession(actionSession);
        }
    }
}
