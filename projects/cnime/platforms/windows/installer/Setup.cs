using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Microsoft.Win32;

// Compiled with the .NET Framework compiler that ships with Windows. Installing, uninstalling and
// the logon task need neither PowerShell nor a VC++ redistributable (docs/124): the payload carries
// the app-local VC++ runtime and the launcher, and the steps below replace the PowerShell scripts.
internal static class Setup
{
    const string PackageHash = "__PACKAGE_SHA256__";
    internal const string Version = "__VERSION__";
    internal const string PayloadId = "__PAYLOAD_ID__";
    internal const string InstallSetManifestSha256 = "__INSTALL_SET_MANIFEST_SHA256__";
    internal const int BridgeProtocolMinor = __BRIDGE_PROTOCOL_MINOR__;
    internal const int NextwordSchema = __NEXTWORD_SCHEMA__;
    // engine-current.json's file set, derived by the build from the validated install set.
    internal static readonly string[] EngineFiles = { __ENGINE_FILES__ };
    internal const string SetPrefix = "install-set/";
    const string PayloadResource = "payload.bin";
    const string UninstallerResource = "uninstaller.exe";
    const string RegistryPath = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\MaNongImeSnapshot";
    const string DisplayName = "当码农想要个输入法";
    const int ReadyTimeoutMilliseconds = 60000;
    static string Cache { get { return Path.Combine(UserData.LocalAppData, "MaNongIme", "Installer", Version); } }

    sealed class Outcome
    {
        internal int Code;
        internal readonly List<string> Notes = new List<string>();
    }

    // What an install has changed so far, for its rollback.
    sealed class Changes
    {
        internal bool HostWasRunning;
        internal bool HostsStopped;
        internal bool MachineSucceeded;
        internal string NewHost;
    }

    [STAThread]
    static int Main(string[] args)
    {
        Native.RestrictDllSearch();
        if (args.Length == 3 && args[0] == "--machine") return Elevated(args[1], args[2]);
        Application.EnableVisualStyles();
        Application.SetCompatibleTextRenderingDefault(false);
        bool verify = args.Length == 2 && args[0] == "--verify";
        // Unattended install for test machines: the same steps as the window, logs in a new directory.
        bool unattended = args.Length == 2 && args[0] == "--install";
        try {
            if (verify || unattended) {
                string output = Path.GetFullPath(args[1]);
                if (Directory.Exists(output) || File.Exists(output)) throw new IOException("The output must be a new directory.");
                if (unattended) RequireSupportedWindows();
                Directory.CreateDirectory(output);
                return Execute(verify ? "Verify" : "Install", output, delegate(string message) { }).Code;
            }
            if (args.Length > 1 || (args.Length == 1 && args[0] != "--uninstall"))
                throw new ArgumentException("Usage: Setup.exe [--uninstall | --verify NEW_DIRECTORY | --install NEW_DIRECTORY]");
            RequireSupportedWindows();
            using (var window = new InstallerWindow(args.Length == 1 || !HasPayload())) Application.Run(window);
            return 0;
        }
        catch (Exception error) {
            if (verify || unattended) return 1;
            MessageBox.Show(error.Message, DisplayName + " · 安装", MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }

    static void RequireSupportedWindows()
    {
        if (!Environment.Is64BitOperatingSystem || Environment.GetEnvironmentVariable("PROCESSOR_ARCHITEW6432") == "ARM64" ||
            Environment.GetEnvironmentVariable("PROCESSOR_ARCHITECTURE") == "ARM64")
            throw new InvalidOperationException("此安装包仅支持 Windows 11 x64。");
        using (RegistryKey key = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion")) {
            int build;
            if (key == null || !Int32.TryParse(Convert.ToString(key.GetValue("CurrentBuildNumber")), out build) || build < 22000)
                throw new InvalidOperationException("此安装包需要 Windows 11 或更高版本。");
        }
    }

    // The elevated copy of this executable: Program Files and the machine-wide TSF registration.
    static int Elevated(string action, string log)
    {
        try {
            Log.Create(log);
            Log.Write("Elevated {0} {1} as {2}", action, Version, WindowsIdentity.GetCurrent().Name);
            if (action == "install") {
                using (Payload payload = OpenPayload(false)) return Machine.Install(payload);
            }
            if (action == "uninstall") return Machine.Uninstall();
            throw new ArgumentException("Unknown machine action: " + action);
        }
        catch (Exception error) {
            Log.Write("Elevated {0} failed: {1}", action, error);
            return 1;
        }
    }

    static int RunElevated(string action, string log)
    {
        var info = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--machine " + action + " " + Native.Quote(log));
        info.UseShellExecute = true;
        info.Verb = "runas";
        info.WindowStyle = ProcessWindowStyle.Hidden;
        try {
            using (Process child = Process.Start(info)) {
                child.WaitForExit();
                Log.Write("Elevated {0} exited with {1}; its log is {2}", action, child.ExitCode, log);
                return child.ExitCode;
            }
        }
        catch (Win32Exception error) {
            if (error.NativeErrorCode == 1223) throw new OperationCanceledException("没有获得管理员授权，系统部分未改动。");
            throw;
        }
    }

    static bool HasPayload()
    {
        using (Stream source = Assembly.GetExecutingAssembly().GetManifestResourceStream(PayloadResource)) return source != null;
    }

    // The parent checks the whole payload against the compiled hash; the elevated child checks
    // every file it writes against the install-set manifest instead.
    static Payload OpenPayload(bool checkPackageHash)
    {
        Stream source = Assembly.GetExecutingAssembly().GetManifestResourceStream(PayloadResource);
        if (source == null) throw new InvalidOperationException("这是卸载程序，不包含安装文件。");
        if (checkPackageHash) {
            using (var sha = new SHA256Cng()) {
                if (Native.Hex(sha.ComputeHash(source)) != PackageHash) throw new InvalidDataException("安装包校验失败，请重新获取安装文件。");
            }
            source.Position = 0;
        }
        return new Payload(source);
    }

    static Outcome Execute(string mode, string output, Action<string> progress)
    {
        Log.Create(Path.Combine(output, "setup.log"));
        var result = new JObject { { "mode", mode }, { "version", Version }, { "payload_id", PayloadId } };
        var outcome = new Outcome();
        outcome.Code = 1;
        try {
            Log.Write("{0} {1} as {2}", mode, Version, WindowsIdentity.GetCurrent().Name);
            if (mode == "Verify") outcome.Code = Verify(output, result);
            else if (mode == "Install") outcome.Code = Install(output, progress, result, outcome);
            else outcome.Code = Uninstall(output, progress, result);
            return outcome;
        }
        catch (Exception error) {
            Log.Write("{0} failed: {1}", mode, error);
            result.Add("error", error.Message);
            throw;
        }
        finally {
            result.Add("exit_code", outcome.Code);
            result.Add("system_mutated", mode != "Verify");
            try { File.WriteAllText(Path.Combine(output, "result.json"), Json.Write(result) + Environment.NewLine, new UTF8Encoding(false)); }
            catch (IOException) { }
        }
    }

    // Only a clean install or a same-generation repair; any other generation goes through the
    // project's quality-gated update.
    static void CheckInstallable(InstallSet set, Dictionary<string, object> current)
    {
        if (!set.HasLauncher || set.HostName != "MaNongImeHost.exe") throw new InvalidDataException("This installer requires the MaNongIme entry points and launcher.");
        string installed = Json.Str(current, "current_install_set_payload_id");
        if (current != null && installed != PayloadId)
            throw new InvalidOperationException("已安装另一个版本（" + Short(installed) + "）。此安装包只做首次安装或同版本修复，不会替换其他版本。");
    }

    static string Short(string id)
    {
        return String.IsNullOrEmpty(id) ? "未知" : id.Substring(0, Math.Min(12, id.Length));
    }

    static bool WasRunning(JObject stop)
    {
        if (stop == null) return false;
        foreach (KeyValuePair<string, object> field in stop.Fields) if (field.Key == "was_running") return (bool)field.Value;
        return false;
    }

    static List<string> TaskArguments(string root, string versionDirectory, InstallSet set)
    {
        string logs = Path.Combine(UserData.Directory_, "logs");
        var arguments = new List<string> { "--stdout", Path.Combine(logs, "model-host.stdout.log"), "--stderr", Path.Combine(logs, "model-host.stderr.log"), "--" };
        arguments.AddRange(Hosts.LaunchArguments(root, versionDirectory, set, UserData.Directory_));
        return arguments;
    }

    static int Install(string output, Action<string> progress, JObject result, Outcome outcome)
    {
        progress("正在验证离线安装包…");
        InstallSet set;
        using (Payload payload = OpenPayload(true)) set = new InstallSet(payload.ReadAll(SetPrefix + InstallSet.ManifestName), InstallSetManifestSha256, PayloadId);
        string root = Machine.InstallRoot;
        Dictionary<string, object> current = Json.ReadObject(Path.Combine(root, Machine.StateName));
        CheckInstallable(set, current);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        result.Add("action", current != null ? "same-generation-repair" : "fresh-install");

        var changes = new Changes();
        changes.HostWasRunning = current != null && Hosts.Owned(Json.Str(current, "current_model_host")).Count > 0;
        result.Add("hosts_running_before", new JObject { { "current", changes.HostWasRunning } });
        try {
            changes.HostsStopped = true;
            result.Add("host_stop", Hosts.Stop(Json.Str(current, "current_model_host")));

            progress("正在安装程序文件；请在管理员确认窗口中选择“是”…");
            int machine = RunElevated("install", Path.Combine(output, "machine.log"));
            if (machine != 0) throw new InvalidOperationException("系统部分安装失败（退出码 " + machine + "），详见 machine.log。");
            changes.MachineSucceeded = true;
            Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
            if (state == null || Json.Str(state, "current_install_set_payload_id") != PayloadId || Json.Str(state, "current_engine_generation_id") != PayloadId)
                throw new InvalidOperationException("Deployment returned success, but the installed state is incomplete.");
            string versionDirectory = Path.GetDirectoryName(Json.Str(state, "current_dll"));
            set.Verify(versionDirectory);
            Machine.CheckEngineCurrent(root, Path.Combine(root, Machine.EngineCurrentName), versionDirectory, set);
            string tool = Json.Str(state, "current_tool");
            string newHost = Json.Str(state, "current_model_host");
            changes.NewHost = newHost;

            progress("正在为当前用户启用输入法…");
            Tsf.Require(Native.Run(tool, new[] { "enable-current-user" }, 60000), "Current-user profile enablement failed");
            if (!Json.True(Tsf.Status(tool), "profile_enabled")) throw new InvalidOperationException("Current-user profile enablement verification failed");
            try { result.Add("user_language", UserLanguage.Set(true)); }
            catch (Exception error) {
                // The input method is registered and enabled; only the switcher entry is missing.
                Log.Write("Could not add the input method to the language list: {0}", error);
                result.Add("user_language_error", error.Message);
                outcome.Notes.Add("没能把输入法加入切换列表，请在“设置 → 时间和语言 → 语言和区域 → 中文(简体) → 语言选项 → 键盘”中添加“" + DisplayName + "”。");
            }

            progress("正在设置登录后自动启动…");
            string runtime = Path.Combine(versionDirectory, "model-runtime");
            List<string> arguments = TaskArguments(root, versionDirectory, set);
            Startup.Register(Startup.TaskName, Path.Combine(runtime, "MaNongImeLauncher.exe"), Native.JoinArguments(arguments), runtime);
            progress("正在启动输入引擎…");
            result.Add("start_now", Startup.StartAndWait(Startup.TaskName, newHost, arguments[1], ReadyTimeoutMilliseconds));
            string settings = Path.Combine(versionDirectory, set.Has("MaNongIme.exe") ? "MaNongIme.exe" : "cnime-settings.exe");
            if (File.Exists(settings)) Shortcut.Create(settings, versionDirectory);

            progress("正在检查仍在使用旧版输入法的应用…");
            JObject scan = TipScan.Scan(Json.Str(state, "current_dll"));
            result.Add("loaded_tip_hosts", scan);
            List<string> stale = TipScan.StaleNames(scan);
            if (stale.Count > 0)
                outcome.Notes.Add("这些应用仍在用旧版输入法，保存后重新打开即可：" + String.Join("、", stale.GetRange(0, Math.Min(6, stale.Count))) + (stale.Count > 6 ? " 等" : "") + "。");
            RegisterUninstaller();
            return 0;
        }
        catch (Exception error) {
            Log.Write("Install failed: {0}", error);
            List<string> failed;
            result.Add("rollback", Rollback(startup, current, changes, out failed));
            string detail = error is OperationCanceledException ? error.Message : "安装未完成：" + error.Message;
            if (failed.Count == 0) detail += "\n已恢复原来的启动项和输入引擎。";
            else detail += "\n以下恢复步骤没有完成：" + String.Join("、", failed) + "。";
            if (changes.MachineSucceeded) {
                // The TIP stays registered, so the user needs a way to remove it.
                try { RegisterUninstaller(); }
                catch (Exception registration) { Log.Write("Could not register the uninstaller after a failure: {0}", registration); }
                detail += "\n程序文件和输入法注册留在系统中：再次运行安装程序即可修复，也可以在“已安装的应用”里卸载。";
            }
            throw new InvalidOperationException(detail, error);
        }
    }

    static JObject Rollback(Startup.Snapshot startup, Dictionary<string, object> current, Changes changes, out List<string> failed)
    {
        var steps = new JObject();
        var notDone = new List<string>();
        Action<string, string, Func<object>> attempt = delegate(string name, string label, Func<object> step) {
            try { steps.Add(name, step()); }
            catch (Exception error) {
                Log.Write("Rollback step {0} failed: {1}", name, error);
                steps.Add(name, new JObject { { "error", error.Message } });
                notDone.Add(label);
            }
        };
        if (changes.NewHost != null) attempt("new_host_stop", "停止新版输入引擎", delegate { return Hosts.Stop(changes.NewHost); });
        attempt("startup_restored", "恢复启动项", delegate { Startup.Restore(startup); return true; });
        if (changes.HostsStopped && changes.HostWasRunning)
            attempt("previous_host_restarted", "重启输入引擎", delegate { return Restart(startup, Json.Str(current, "current_model_host"), Machine.InstallRoot); });
        failed = notDone;
        return steps;
    }

    // Starts the restored logon task that runs this host and waits for the host process.
    static JObject Restart(Startup.Snapshot startup, string hostPath, string root)
    {
        if (Startup.TaskPointsInto(startup, Startup.TaskName, root) && Startup.StartIfPresent(Startup.TaskName)) {
            DateTime deadline = DateTime.UtcNow.AddSeconds(30);
            while (DateTime.UtcNow < deadline) {
                if (Hosts.Owned(hostPath).Count > 0) return new JObject { { "task", Startup.TaskName }, { "host_running", true } };
                Thread.Sleep(200);
            }
            throw new TimeoutException("The restored task " + Startup.TaskName + " did not start " + hostPath);
        }
        return new JObject { { "task", null }, { "host_running", false }, { "reason", "no logon task to restart; the host starts at the next sign-in" } };
    }

    static int Uninstall(string output, Action<string> progress, JObject result)
    {
        string root = Machine.InstallRoot;
        Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string tool = Machine.FindTool(root, state);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        if (tool == null) {
            if (Directory.Exists(root)) throw new FileNotFoundException("找不到已安装的管理工具，无法安全卸载。");
            // Nothing is installed; clear what this user's earlier install left.
            Startup.Remove(Startup.TaskName);
            Shortcut.Remove();
            Registry.CurrentUser.DeleteSubKeyTree(RegistryPath, false);
            result.Add("status", "not-installed");
            return 0;
        }
        string host = Json.Str(state, "current_model_host");
        progress("正在停止输入引擎…");
        JObject stop = Hosts.Stop(host);
        result.Add("host_stop", stop);
        Startup.Remove(Startup.TaskName);
        bool profileEnabled = Json.True(Tsf.Status(tool), "profile_enabled");
        bool tipPresent = UserLanguage.TipPresent();
        bool profileDisabled = false;
        int code;
        try {
            // Before UAC: an over-the-shoulder administrator has a different HKCU hive.
            Tsf.Require(Native.Run(tool, new[] { "disable-current-user" }, 60000), "Current-user profile disablement failed");
            profileDisabled = true;
            try { result.Add("user_language", UserLanguage.Set(false)); }
            catch (Exception error) {
                // Unregistering the TIP below removes the input method for every account anyway.
                Log.Write("Could not remove the input method from the language list: {0}", error);
                result.Add("user_language_error", error.Message);
            }
            progress("正在移除系统注册和程序文件；请在管理员确认窗口中选择“是”…");
            code = RunElevated("uninstall", Path.Combine(output, "machine.log"));
        }
        catch (Exception) {
            RestoreAfterFailedUninstall(tool, profileDisabled && profileEnabled, profileDisabled && tipPresent, startup, stop);
            throw;
        }
        if (code == 0 || code == 3) {
            Shortcut.Remove();
            if (code == 0) Registry.CurrentUser.DeleteSubKeyTree(RegistryPath, false);
            return code;
        }
        RestoreAfterFailedUninstall(tool, profileEnabled, tipPresent, startup, stop);
        throw new InvalidOperationException("卸载失败（退出码 " + code + "），已尝试恢复原状态，详见 machine.log。");
    }

    static void RestoreAfterFailedUninstall(string tool, bool enableProfile, bool addTip, Startup.Snapshot startup, JObject stop)
    {
        try {
            if (enableProfile) Tsf.Require(Native.Run(tool, new[] { "enable-current-user" }, 60000), "Profile enablement failed");
            if (addTip) UserLanguage.Set(true);
        }
        catch (Exception error) { Log.Write("Could not restore the current user's input method: {0}", error); }
        try {
            Startup.Restore(startup);
            if (WasRunning(stop)) Startup.StartIfPresent(Startup.TaskName);
        }
        catch (Exception error) { Log.Write("Could not restore the model-host startup: {0}", error); }
    }

    static void RegisterUninstaller()
    {
        Directory.CreateDirectory(Cache);
        string uninstaller = Path.Combine(Cache, "MaNongIme-Uninstall.exe");
        using (Stream source = Assembly.GetExecutingAssembly().GetManifestResourceStream(UninstallerResource)) {
            // The cached uninstaller has no payload; it only needs what is installed.
            if (source == null) File.Copy(Assembly.GetExecutingAssembly().Location, uninstaller, true);
            else using (var target = new FileStream(uninstaller, FileMode.Create, FileAccess.Write)) source.CopyTo(target);
        }
        using (RegistryKey key = Registry.CurrentUser.CreateSubKey(RegistryPath)) {
            key.SetValue("DisplayName", DisplayName);
            key.SetValue("DisplayVersion", Version);
            key.SetValue("Publisher", "MaNongIme");
            key.SetValue("UninstallString", "\"" + uninstaller + "\" --uninstall");
            key.SetValue("DisplayIcon", uninstaller);
            key.SetValue("NoModify", 1, RegistryValueKind.DWord);
            key.SetValue("NoRepair", 1, RegistryValueKind.DWord);
        }
    }

    // Checks the package and the runtime it carries, and writes the plans, without changing the system.
    static int Verify(string output, JObject result)
    {
        string content = Path.Combine(output, "content");
        string setRoot = Path.Combine(content, "install-set");
        InstallSet set;
        var watch = Stopwatch.StartNew();
        using (Payload payload = OpenPayload(true)) {
            result.Add("package_sha256_ms", watch.ElapsedMilliseconds);
            set = new InstallSet(payload.ReadAll(SetPrefix + InstallSet.ManifestName), InstallSetManifestSha256, PayloadId);
            watch.Restart();
            set.Extract(payload, SetPrefix, setRoot);
            var others = new List<Payload.Target>();
            foreach (string path in payload.Paths)
                if (!path.StartsWith(SetPrefix, StringComparison.Ordinal)) others.Add(new Payload.Target(path, InstallSet.Local(content, path), payload.Sha256(path)));
            payload.Extract(others);
            result.Add("extract_ms", watch.ElapsedMilliseconds);
        }
        watch.Restart();
        set.Verify(setRoot);
        result.Add("install_set_verify_ms", watch.ElapsedMilliseconds);
        Tsf.Require(Native.Run(Path.Combine(content, @"tools\cnime-lexicon.exe"), new[] { "inspect", "--model", Path.Combine(setRoot, "system.lexicon") }, 600000),
            "The packaged dictionary failed inspection");
        // The launcher links the CRT statically; the host and the tool load the app-local VC++ runtime.
        ProcessResult launcher = Native.Run(Path.Combine(setRoot, @"model-runtime\MaNongImeLauncher.exe"), new string[0], 30000);
        if (launcher.ExitCode != 2) throw new InvalidDataException("The launcher did not start: exit code " + launcher.ExitCode);
        ProcessResult probe = Native.Run(Path.Combine(setRoot, @"model-runtime\" + set.HostName),
            new[] { "--shutdown-existing", "true", "--accept-timeout-ms", "200", "--io-timeout-ms", "200", "--test-endpoint-scope", "setup-verify-" + Guid.NewGuid().ToString("N").Substring(0, 12) }, 30000);
        RequireLoaded(set.HostName, probe.ExitCode);
        ProcessResult status = Native.Run(Path.Combine(setRoot, set.ToolName), new[] { "status", "--json" }, 30000);
        RequireLoaded(set.ToolName, status.ExitCode);
        Json.ParseObject(status.Output);
        result.Add("runtime_probe", new JObject { { "launcher_exit_code", launcher.ExitCode }, { "host_exit_code", probe.ExitCode }, { "tool_exit_code", status.ExitCode } });

        string root = Machine.InstallRoot;
        Dictionary<string, object> current = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string refusal = null;
        try { CheckInstallable(set, current); }
        catch (Exception error) { refusal = error.Message; }
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        string versionDirectory = Path.Combine(root, "versions", PayloadId);
        string runtime = Path.Combine(versionDirectory, "model-runtime");
        JObject engine = Machine.EngineCurrent(root, versionDirectory, set, Json.Str(current, "current_engine_generation_id"));
        File.WriteAllText(Path.Combine(output, "engine-current.preview.json"), Json.Write(engine) + Environment.NewLine, new UTF8Encoding(false));
        var plan = new JObject {
            { "schema", "cnime-windows-installer-plan-v1" },
            { "status", refusal == null ? "prepared" : "refused" },
            { "system_mutated", false },
            { "refusal", refusal },
            { "action", current != null ? "same-generation-repair" : "fresh-install" },
            { "install_root", root },
            { "current_payload_id", Json.Str(current, "current_install_set_payload_id") },
            { "version_directory", versionDirectory },
            { "startup_before", startup.Describe() },
            { "user_data_destination", UserData.Directory_ },
            { "task_command", Path.Combine(runtime, "MaNongImeLauncher.exe") },
            { "task_arguments", Native.JoinArguments(TaskArguments(root, versionDirectory, set)) },
            { "task_working_directory", runtime },
            { "language_tip_present", UserLanguage.TipPresent() },
            { "uninstall_tool", Machine.FindTool(root, current) } };
        result.Add("plan", plan);
        File.WriteAllText(Path.Combine(output, "plan.json"), Json.Write(plan) + Environment.NewLine, new UTF8Encoding(false));
        if (refusal != null) throw new InvalidOperationException(refusal);
        return 0;
    }

    // Loader failures mean a DLL the package should carry is missing or wrong.
    static void RequireLoaded(string name, int exitCode)
    {
        foreach (uint status in new uint[] { 0xC0000135, 0xC0000138, 0xC0000139, 0xC000007B, 0xC0000142 })
            if (exitCode == unchecked((int)status)) throw new InvalidDataException(name + " could not load its DLLs: 0x" + status.ToString("X8"));
    }

    sealed class InstallerWindow : Form
    {
        readonly bool uninstall;
        readonly Label status = new Label();
        readonly Button action = new Button();
        readonly Button close = new Button();
        readonly ProgressBar bar = new ProgressBar();
        bool busy;

        public InstallerWindow(bool remove)
        {
            uninstall = remove;
            Text = remove ? "卸载" + DisplayName : "安装" + DisplayName;
            ClientSize = new Size(580, 345); StartPosition = FormStartPosition.CenterScreen;
            FormBorderStyle = FormBorderStyle.FixedDialog; MaximizeBox = false;
            Font = new Font("Microsoft YaHei UI", 10F); BackColor = Color.FromArgb(250, 248, 244);
            var heading = new Label { Text = remove ? "卸载" + DisplayName : DisplayName, Location = new Point(28, 24), Size = new Size(520, 42), Font = new Font("Microsoft YaHei UI", 22F, FontStyle.Bold) };
            var detail = new Label { Location = new Point(30, 86), Size = new Size(515, 105), Text = remove ?
                "移除输入法注册和程序文件，保留你的个人学习数据。\n若应用正在占用输入法，请保存工作并关闭相关应用后重试。" :
                "Windows 11 x64 · 离线安装\n包含程序、词库、模型和所需的微软 VC++ 运行库文件。\n不需要 PowerShell，也不另装 VC++ 运行库。\n首次安装或同版修复；需要管理员授权。" };
            status.SetBounds(30, 196, 515, 56); status.Text = "版本 " + Version;
            bar.SetBounds(30, 258, 515, 6); bar.Visible = false;
            action.Text = remove ? "开始卸载" : "开始安装"; action.SetBounds(325, 285, 105, 36);
            close.Text = "关闭"; close.SetBounds(445, 285, 100, 36); close.Click += delegate { Close(); };
            action.Click += delegate { RunOperation(); };
            FormClosing += delegate(object sender, FormClosingEventArgs e) { if (busy) e.Cancel = true; };
            Controls.AddRange(new Control[] { heading, detail, status, bar, action, close });
        }

        void RunOperation()
        {
            busy = true; action.Enabled = false; close.Enabled = false; bar.Visible = true; bar.Style = ProgressBarStyle.Marquee;
            string output = Path.Combine(Path.GetTempPath(), "MaNongIme-Setup-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(output);
            var worker = new BackgroundWorker(); worker.WorkerReportsProgress = true;
            worker.ProgressChanged += delegate(object sender, ProgressChangedEventArgs e) { status.Text = (string)e.UserState; };
            worker.DoWork += delegate(object sender, DoWorkEventArgs e) {
                e.Result = Execute(uninstall ? "Uninstall" : "Install", output, delegate(string message) { worker.ReportProgress(0, message); });
            };
            worker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e) {
                busy = false; close.Enabled = true; bar.Visible = false;
                var outcome = e.Error == null ? (Outcome)e.Result : null;
                if (outcome != null && outcome.Code == 0) {
                    status.Text = uninstall ? "卸载完成。个人学习数据已保留。" : "安装完成。使用 Win + 空格切换到" + DisplayName + "。";
                    if (outcome.Notes.Count > 0) MessageBox.Show(String.Join("\n\n", outcome.Notes), Text, MessageBoxButtons.OK, MessageBoxIcon.Information);
                }
                else {
                    status.Text = outcome != null && outcome.Code == 3 ? "输入法已注销；请关闭占用它的应用后再次卸载。" : "操作未完成，请查看日志中的具体原因。";
                    action.Enabled = true;
                    MessageBox.Show((e.Error == null ? status.Text : e.Error.Message) + "\n\n日志：" + Path.Combine(output, "setup.log"), Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            };
            worker.RunWorkerAsync();
        }
    }
}
