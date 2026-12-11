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
        internal bool DegradedToSystemFont;
        internal string LogPath;
        internal string SettingsExecutable;
        internal readonly List<string> Notes = new List<string>();
        internal readonly List<string> StaleUserApps = new List<string>();
        internal readonly List<string> StaleDllPaths = new List<string>();
        internal readonly List<int> StaleUserPids = new List<int>();
    }

    // What an install has changed so far, for its rollback.
    sealed class Changes
    {
        internal bool HostWasRunning;
        internal bool HostsStopped;
        internal bool MachineSucceeded;
        internal bool Upgraded;
        internal bool RegistrationRolledBack;
        internal bool ConfigTouched;
        internal string PreviousDll;
        internal string ConfigPath;
        internal byte[] PreviousConfigBytes;
        internal string NewHost;
    }

    [STAThread]
    static int Main(string[] args)
    {
        Native.RestrictDllSearch();
        if (args.Length == 3 && args[0] == "--machine") return Elevated(args[1], args[2]);
        if (args.Length == 5 && args[0] == "--machine" && args[1] == "install-font") return ElevatedInstallFont(args[2], args[3], args[4]);
        if (args.Length == 4 && args[0] == "--machine" && args[1] == "rollback") return ElevatedRollback(args[2], args[3]);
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
                return Execute(verify ? "Verify" : "Install", output, null, delegate(string message) { }).Code;
            }
            if (args.Length > 1 || (args.Length == 1 && args[0] != "--uninstall"))
                throw new ArgumentException("Usage: Setup.exe [--uninstall | --verify NEW_DIRECTORY | --install NEW_DIRECTORY]");
            RequireSupportedWindows();
            using (var window = new InstallerDialog(CreateDialogOptions(args.Length == 1 || !HasPayload()))) Application.Run(window);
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
                using (Payload payload = OpenPayload(false)) return Machine.Install(payload, null, null);
            }
            if (action == "uninstall") return Machine.Uninstall();
            throw new ArgumentException("Unknown machine action: " + action);
        }
        catch (Exception error) {
            Log.Write("Elevated {0} failed: {1}", action, error);
            return 1;
        }
    }

    static int ElevatedInstallFont(string fontId, string stagedFontPath, string log)
    {
        try {
            Log.Create(log);
            Log.Write("Elevated install-font {0} ({1}) as {2}", Version, fontId, WindowsIdentity.GetCurrent().Name);
            using (Payload payload = OpenPayload(false)) return Machine.Install(payload, fontId, stagedFontPath);
        }
        catch (Exception error) {
            Log.Write("Elevated install-font failed: {0}", error);
            return 1;
        }
    }

    static int ElevatedRollback(string previousDll, string log)
    {
        try {
            Log.Create(log);
            Log.Write("Elevated rollback {0} -> {1} as {2}", Version, previousDll, WindowsIdentity.GetCurrent().Name);
            return Machine.RollbackRegistration(previousDll);
        }
        catch (Exception error) {
            Log.Write("Elevated rollback failed: {0}", error);
            return 1;
        }
    }

    static int RunElevated(string action, string log)
    {
        return RunElevatedArgs(action + " " + Native.Quote(log), action, log);
    }

    static int RunElevatedArgs(string arguments, string action, string log)
    {
        var info = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--machine " + arguments);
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

    static Outcome Execute(string mode, string output, InstallerUserChoice userChoice, Action<string> progress)
    {
        string logPath = Path.Combine(output, "setup.log");
        Log.Create(logPath);
        var result = new JObject { { "mode", mode }, { "version", Version }, { "payload_id", PayloadId } };
        var outcome = new Outcome();
        outcome.Code = 1;
        outcome.LogPath = logPath;
        try {
            Log.Write("{0} {1} as {2}", mode, Version, WindowsIdentity.GetCurrent().Name);
            if (mode == "Verify") outcome.Code = Verify(output, result);
            else if (mode == "Install") outcome.Code = Install(output, userChoice, progress, result, outcome);
            else outcome.Code = Uninstall(output, progress, result, outcome);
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

    static string DescribeInstallAction(InstallSet set, string root, Dictionary<string, object> current)
    {
        if (!set.HasLauncher || set.HostName != "MaNongImeHost.exe")
            throw new InvalidDataException("This installer requires the MaNongIme entry points and launcher.");
        bool uninstallPending = File.Exists(Path.Combine(root, "uninstall-pending.json"));
        string installed = Json.Str(current, "current_install_set_payload_id");
        if (current == null || uninstallPending || String.IsNullOrEmpty(installed))
            return "fresh-install";
        if (String.Equals(installed, PayloadId, StringComparison.OrdinalIgnoreCase))
            return "same-generation-repair";
        return "upgrade";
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

    static InstallerUserChoice PrepareInstallChoiceAndFont(
        InstallerUserChoice requested,
        Action<string> progress,
        JObject result,
        Outcome outcome,
        out Machine.DownloadableFontSpec targetSpec,
        out string stagedFontPath)
    {
        targetSpec = null;
        stagedFontPath = null;

        var effective = new InstallerUserChoice();
        if (requested != null) {
            effective.Orientation = requested.Orientation;
            effective.SizePreset = requested.SizePreset;
            effective.FontChoice = requested.FontChoice;
            effective.OnFontDownloadFailure = requested.OnFontDownloadFailure;
        }
        else {
            ExistingUserAppearance existing = UserPreferences.Inspect(UserPreferences.DefaultConfigPath);
            Machine.DownloadableFontSpec wenKaiSpec = Machine.FindDownloadableFont("lxgw-wenkai");
            string installedWenKai = UserPreferences.DetectInstalledFontFamily(wenKaiSpec);
            if (!existing.Exists || existing.FontGeneration == 0) {
                if (!String.IsNullOrEmpty(installedWenKai)) {
                    effective.FontChoice = InstallerFontChoice.LxgwWenKai;
                    effective.ResolvedFontFamily = installedWenKai;
                    result.Add("font_preparation", new JObject {
                        { "id", wenKaiSpec.Id },
                        { "family", installedWenKai },
                        { "already_installed", true },
                        { "download_needed", false }
                    });
                }
                else {
                    // Unattended CLI --install stays offline for air-gapped sandboxes.
                    effective.FontChoice = InstallerFontChoice.SystemYaHei;
                    result.Add("font_preparation", new JObject {
                        { "choice", effective.FontChoice.ToString() },
                        { "download_needed", false },
                        { "reason", "unattended-offline" }
                    });
                }
            }
            else {
                effective.FontChoice = InstallerFontChoice.KeepExisting;
                result.Add("font_preparation", new JObject {
                    { "choice", effective.FontChoice.ToString() },
                    { "download_needed", false },
                    { "reason", "unattended-keep-existing" }
                });
            }
            return effective;
        }

        if (effective.FontChoice == InstallerFontChoice.KeepExisting) {
            ExistingUserAppearance existing = UserPreferences.Inspect(UserPreferences.DefaultConfigPath);
            if (!existing.Exists ||
                String.Equals(existing.Font, UserPreferences.DefaultFontFamily, StringComparison.OrdinalIgnoreCase) ||
                existing.Font == "霞鹜文楷" ||
                existing.Font == "霞鶩文楷") {
                targetSpec = Machine.FindDownloadableFont("lxgw-wenkai");
            }
            else if (String.Equals(existing.Font, UserPreferences.SourceHanSansFontFamily, StringComparison.OrdinalIgnoreCase) ||
                existing.Font == "思源黑体" ||
                String.Equals(existing.Font, "Source Han Sans CN", StringComparison.OrdinalIgnoreCase) ||
                existing.Font == "思源黑体 CN") {
                targetSpec = Machine.FindDownloadableFont("source-han-sans");
            }
        }
        else {
            targetSpec = UserPreferences.SpecForFontChoice(effective.FontChoice);
        }

        if (targetSpec == null) {
            result.Add("font_preparation", new JObject {
                { "choice", effective.FontChoice.ToString() },
                { "download_needed", false }
            });
            return effective;
        }

        string installedFamily = UserPreferences.DetectInstalledFontFamily(targetSpec);
        if (!String.IsNullOrEmpty(installedFamily)) {
            effective.ResolvedFontFamily = installedFamily;
            result.Add("font_preparation", new JObject {
                { "id", targetSpec.Id },
                { "family", installedFamily },
                { "already_installed", true },
                { "download_needed", false }
            });
            return effective;
        }

        string downloadDir = Path.Combine(Cache, "fonts");
        string candidatePath = Path.Combine(downloadDir, targetSpec.FileName);
        while (true) {
            try {
                if (File.Exists(candidatePath)) {
                    try {
                        Machine.VerifyDownloadedFontFile(targetSpec, candidatePath);
                        stagedFontPath = candidatePath;
                        break;
                    }
                    catch (Exception) {
                        try { File.Delete(candidatePath); }
                        catch (IOException) { }
                    }
                }
                UserPreferences.DownloadFontWithFallback(targetSpec, candidatePath, progress);
                stagedFontPath = candidatePath;
                break;
            }
            catch (Exception error) {
                Log.Write("Font download preparation failed for {0}: {1}", targetSpec.Id, error.Message);
                InstallerFontFailureAction action = effective.OnFontDownloadFailure != null
                    ? effective.OnFontDownloadFailure(targetSpec.DisplayName, error.Message)
                    : InstallerFontFailureAction.FallbackSystemYaHei;
                if (action == InstallerFontFailureAction.Retry) continue;
                if (action == InstallerFontFailureAction.FallbackSystemYaHei) {
                    string fallbackName = targetSpec.DisplayName;
                    targetSpec = null;
                    stagedFontPath = null;
                    effective.FontChoice = InstallerFontChoice.SystemYaHei;
                    effective.ResolvedFontFamily = null;
                    outcome.DegradedToSystemFont = true;
                    outcome.Notes.Add("未能下载" + fallbackName + "字体，已先使用系统自带微软雅黑完成安装。");
                    result.Add("font_preparation", new JObject {
                        { "choice", effective.FontChoice.ToString() },
                        { "download_needed", true },
                        { "downloaded", false },
                        { "fallback_reason", error.Message }
                    });
                    return effective;
                }
                throw new OperationCanceledException("已取消安装，系统未作改动。", error);
            }
        }

        result.Add("font_preparation", new JObject {
            { "id", targetSpec.Id },
            { "family", targetSpec.FamilyName },
            { "already_installed", false },
            { "download_needed", true },
            { "downloaded", true }
        });
        return effective;
    }

    static int Install(string output, InstallerUserChoice userChoice, Action<string> progress, JObject result, Outcome outcome)
    {
        progress("正在验证安装包…");
        InstallSet set;
        using (Payload payload = OpenPayload(true)) set = new InstallSet(payload.ReadAll(SetPrefix + InstallSet.ManifestName), InstallSetManifestSha256, PayloadId);
        Machine.DownloadableFontSpec targetFontSpec;
        string stagedFontPath;
        InstallerUserChoice effectiveChoice = PrepareInstallChoiceAndFont(userChoice, progress, result, outcome, out targetFontSpec, out stagedFontPath);
        string root = Machine.InstallRoot;
        Dictionary<string, object> current = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string action = DescribeInstallAction(set, root, current);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        result.Add("action", action);

        var changes = new Changes();
        changes.Upgraded = action == "upgrade";
        changes.PreviousDll = Json.Str(current, "current_dll");
        changes.HostWasRunning = Hosts.SameSessionCount() > 0 || (current != null && Hosts.Owned(Json.Str(current, "current_model_host")).Count > 0);
        result.Add("hosts_running_before", new JObject { { "current", changes.HostWasRunning } });
        try {
            if (changes.Upgraded) progress("正在停止旧版本输入引擎…");
            changes.HostsStopped = true;
            StopInstalledHosts(root, current, result);

            progress(changes.Upgraded
                ? "正在覆盖更新系统文件；请在管理员确认窗口中选择“是”…"
                : "正在安装程序文件；请在管理员确认窗口中选择“是”…");
            string machineLog = Path.Combine(output, "machine.log");
            int machine = (targetFontSpec != null && !String.IsNullOrEmpty(stagedFontPath))
                ? RunElevatedArgs("install-font " + Native.Quote(targetFontSpec.Id) + " " + Native.Quote(stagedFontPath) + " " + Native.Quote(machineLog), "install-font", machineLog)
                : RunElevated("install", machineLog);
            if (machine != 0) throw new InvalidOperationException("系统部分安装失败（退出码 " + machine + "），详见 machine.log。");
            changes.MachineSucceeded = true;
            if (!String.IsNullOrEmpty(stagedFontPath) && File.Exists(stagedFontPath)) {
                try {
                    File.Delete(stagedFontPath);
                    string stagedDir = Path.GetDirectoryName(stagedFontPath);
                    if (!String.IsNullOrEmpty(stagedDir) && Directory.Exists(stagedDir) && Directory.GetFileSystemEntries(stagedDir).Length == 0) {
                        Directory.Delete(stagedDir);
                    }
                }
                catch (IOException) { }
            }
            Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
            if (state == null || Json.Str(state, "current_install_set_payload_id") != PayloadId || Json.Str(state, "current_engine_generation_id") != PayloadId)
                throw new InvalidOperationException("Deployment returned success, but the installed state is incomplete.");
            string versionDirectory = Json.Str(state, "current_version_directory");
            if (String.IsNullOrEmpty(versionDirectory)) {
                string currentToolPath = Json.Str(state, "current_tool");
                versionDirectory = String.IsNullOrEmpty(currentToolPath)
                    ? Path.GetDirectoryName(Json.Str(state, "current_dll"))
                    : Path.GetDirectoryName(currentToolPath);
            }
            set.Verify(versionDirectory);
            Machine.CheckEngineCurrent(root, Path.Combine(root, Machine.EngineCurrentName), versionDirectory, set);
            string tool = Json.Str(state, "current_tool");
            string newHost = Json.Str(state, "current_model_host");
            changes.NewHost = newHost;
            if (targetFontSpec != null) {
                string sysFontPath = Machine.SystemFontPathFor(targetFontSpec);
                bool fontActivated = Native.ActivateSystemFont(sysFontPath);
                result.Add("system_font", new JObject {
                    { "id", targetFontSpec.Id },
                    { "path", sysFontPath },
                    { "present", File.Exists(sysFontPath) },
                    { "session_activated", fontActivated }
                });
            }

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

            if (Hosts.SameSessionCount() > 0) {
                progress("正在停止残留输入引擎以应用设置…");
                result.Add("host_stop_post_machine", Hosts.Stop(newHost));
            }

            string configPath = UserPreferences.DefaultConfigPath;
            changes.ConfigPath = configPath;
            changes.PreviousConfigBytes = File.Exists(configPath) ? File.ReadAllBytes(configPath) : null;
            changes.ConfigTouched = true;
            if (userChoice != null || effectiveChoice.FontChoice == InstallerFontChoice.SystemYaHei) {
                progress("正在应用界面与候选布局设置…");
                result.Add("user_preferences", UserPreferences.Apply(configPath, effectiveChoice));
            }

            progress("正在设置登录后自动启动…");
            string runtime = Path.Combine(versionDirectory, "model-runtime");
            List<string> arguments = TaskArguments(root, versionDirectory, set);
            Startup.Register(Startup.TaskName, Path.Combine(runtime, "MaNongImeLauncher.exe"), Native.JoinArguments(arguments), runtime);
            progress("正在启动输入引擎…");
            result.Add("start_now", Startup.StartAndWait(Startup.TaskName, newHost, arguments[1], ReadyTimeoutMilliseconds));
            string settings = Path.Combine(versionDirectory, set.Has("MaNongIme.exe") ? "MaNongIme.exe" : "cnime-settings.exe");
            if (File.Exists(settings)) {
                Shortcut.Create(settings, versionDirectory);
                outcome.SettingsExecutable = settings;
            }

            progress("正在检查仍在使用旧版输入法的应用…");
            JObject scan = TipScan.Scan(Json.Str(state, "current_dll"), Json.Str(state, "current_sha256"));
            result.Add("loaded_tip_hosts", scan);
            List<string> userApps = TipScan.StaleUserAppNames(scan);
            List<string> shellHosts = TipScan.StaleShellHostNames(scan);
            List<string> staleDllPaths = TipScan.StaleDllPaths(scan);
            List<int> staleUserPids = TipScan.StaleUserPids(scan);
            outcome.StaleUserApps.AddRange(userApps);
            outcome.StaleDllPaths.AddRange(staleDllPaths);
            outcome.StaleUserPids.AddRange(staleUserPids);
            if (userApps.Count > 0) {
                outcome.Notes.Add("输入引擎已立即更新；以下已打开的应用重开后将切换至新版桥接层：" +
                    String.Join("、", userApps.GetRange(0, Math.Min(6, userApps.Count))) +
                    (userApps.Count > 6 ? " 等" : "") + "（无需重启电脑）。");
            }
            else if (shellHosts.Count > 0) {
                outcome.Notes.Add("新输入引擎已立即生效，无需重启电脑（Windows 桌面外壳将在下次注销或登录时自动切换新版桥接层）。");
            }
            RegisterUninstaller();
            if (userChoice != null || effectiveChoice.FontChoice == InstallerFontChoice.SystemYaHei) {
                string savedPrefsPath = Path.ChangeExtension(configPath, "saved-preferences.json");
                if (File.Exists(savedPrefsPath)) {
                    try { File.Delete(savedPrefsPath); }
                    catch (Exception) { }
                }
            }
            return 0;
        }
        catch (Exception error) {
            Log.Write("Install failed: {0}", error);
            List<string> failed;
            result.Add("rollback", Rollback(output, startup, current, changes, out failed));
            string detail = error is OperationCanceledException ? error.Message : "安装未完成：" + error.Message;
            if (failed.Count == 0) detail += changes.RegistrationRolledBack ? "\n已恢复原来的版本、启动项和输入引擎。" : "\n已恢复原来的启动项和输入引擎。";
            else detail += "\n以下恢复步骤没有完成：" + String.Join("、", failed) + "。";
            if (changes.MachineSucceeded && !changes.RegistrationRolledBack) {
                // The TIP stays registered, so the user needs a way to remove it.
                try { RegisterUninstaller(); }
                catch (Exception registration) { Log.Write("Could not register the uninstaller after a failure: {0}", registration); }
                detail += "\n程序文件和输入法注册留在系统中：再次运行安装程序即可修复，也可以在“已安装的应用”里卸载。";
            }
            throw new InvalidOperationException(detail, error);
        }
    }

    static JObject Rollback(string output, Startup.Snapshot startup, Dictionary<string, object> current, Changes changes, out List<string> failed)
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
        if (changes.ConfigTouched && !String.IsNullOrEmpty(changes.ConfigPath)) {
            attempt("user_preferences_restored", "恢复个人外观配置", delegate {
                if (changes.PreviousConfigBytes != null) {
                    string dir = Path.GetDirectoryName(changes.ConfigPath);
                    if (!String.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
                    File.WriteAllBytes(changes.ConfigPath, changes.PreviousConfigBytes);
                }
                else if (File.Exists(changes.ConfigPath)) {
                    File.Delete(changes.ConfigPath);
                }
                return true;
            });
        }
        if (changes.MachineSucceeded && changes.Upgraded && !String.IsNullOrEmpty(changes.PreviousDll) && File.Exists(changes.PreviousDll)) {
            attempt("registration_restored", "恢复旧版输入法注册", delegate {
                int code = RunElevatedArgs("rollback " + Native.Quote(changes.PreviousDll) + " " + Native.Quote(Path.Combine(output, "machine-rollback.log")),
                    "rollback", Path.Combine(output, "machine-rollback.log"));
                if (code != 0) throw new InvalidOperationException("Rollback exited with " + code);
                changes.RegistrationRolledBack = true;
                return true;
            });
        }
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
            bool hasExactHost = !String.IsNullOrEmpty(hostPath) && File.Exists(hostPath);
            DateTime deadline = DateTime.UtcNow.AddSeconds(30);
            while (DateTime.UtcNow < deadline) {
                bool running = hasExactHost ? Hosts.Owned(hostPath).Count > 0 : Hosts.SameSessionCount() > 0;
                if (running) return new JObject { { "task", Startup.TaskName }, { "host_running", true } };
                Thread.Sleep(200);
            }
            throw new TimeoutException("The restored task " + Startup.TaskName + " did not start " + (hostPath ?? "model host"));
        }
        return new JObject { { "task", null }, { "host_running", false }, { "reason", "no logon task to restart; the host starts at the next sign-in" } };
    }

    static void StopInstalledHosts(string root, Dictionary<string, object> state, JObject result)
    {
        string recordedHost = Json.Str(state, "current_model_host");
        if (!String.IsNullOrEmpty(recordedHost) && File.Exists(recordedHost)) {
            result.Add("host_stop", Hosts.Stop(recordedHost));
            return;
        }
        string versions = Path.Combine(root, "versions");
        string fallback = null;
        if (Directory.Exists(versions)) {
            foreach (string exeName in new[] { "MaNongImeHost.exe", "ime-host-windows.exe" }) {
                foreach (string exe in Directory.GetFiles(versions, exeName, SearchOption.AllDirectories)) {
                    if (exe.IndexOf(".pending-delete-", StringComparison.OrdinalIgnoreCase) < 0 &&
                        exe.IndexOf("\\" + Machine.TrashDirName + "\\", StringComparison.OrdinalIgnoreCase) < 0) {
                        result.Add("host_stop", Hosts.Stop(exe));
                        return;
                    }
                    if (fallback == null) fallback = exe;
                }
            }
        }
        result.Add("host_stop", Hosts.Stop(fallback ?? recordedHost));
    }

    static int Uninstall(string output, Action<string> progress, JObject result, Outcome outcome)
    {
        string root = Machine.InstallRoot;
        Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string tool = Machine.FindTool(root, state);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        if (tool == null && !Directory.Exists(root) && !Machine.HasMachineRegistration()) {
            // Nothing is installed; clear what this user's earlier install left.
            progress("正在清理用户启动项与快捷方式…");
            Startup.Remove(Startup.TaskName);
            Shortcut.Remove();
            Registry.CurrentUser.DeleteSubKeyTree(RegistryPath, false);
            result.Add("status", "not-installed");
            return 0;
        }
        progress("正在停止输入引擎…");
        JObject stop = null;
        var stopResult = new JObject();
        StopInstalledHosts(root, state, stopResult);
        foreach (KeyValuePair<string, object> field in stopResult.Fields) {
            result.Add(field.Key, field.Value);
            if (field.Key == "host_stop") stop = field.Value as JObject;
        }
        Startup.Remove(Startup.TaskName);
        bool profileEnabled = tool != null && Json.True(Tsf.Status(tool), "profile_enabled");
        bool tipPresent = UserLanguage.TipPresent();
        bool profileDisabled = false;
        int code;
        try {
            if (tool != null) {
                // Before UAC: an over-the-shoulder administrator has a different HKCU hive.
                Tsf.Require(Native.Run(tool, new[] { "disable-current-user" }, 60000), "Current-user profile disablement failed");
                profileDisabled = true;
            }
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
        if (code == 0 || code == 2) {
            progress("正在清理快捷方式与卸载登记…");
            Shortcut.Remove();
            Registry.CurrentUser.DeleteSubKeyTree(RegistryPath, false);
            if (code == 2)
                outcome.Notes.Add("输入法已注销并可立即重装新版；个别正被桌面窗口占用的 DLL 将在下次重启 Windows 后自动删除。");
            return code;
        }
        RestoreAfterFailedUninstall(tool, profileEnabled, tipPresent, startup, stop);
        throw new InvalidOperationException("卸载失败（退出码 " + code + "），已尝试恢复原状态，详见 machine.log。");
    }

    static void RestoreAfterFailedUninstall(string tool, bool enableProfile, bool addTip, Startup.Snapshot startup, JObject stop)
    {
        try {
            if (tool != null && enableProfile) Tsf.Require(Native.Run(tool, new[] { "enable-current-user" }, 60000), "Profile enablement failed");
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
        string installerRoot = Path.GetDirectoryName(Cache);
        if (Directory.Exists(installerRoot)) {
            foreach (string sibling in Directory.GetDirectories(installerRoot)) {
                if (!Native.SamePath(sibling, Cache)) {
                    try { Directory.Delete(sibling, true); }
                    catch (Exception) { }
                }
            }
        }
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
        foreach (Machine.DownloadableFontSpec spec in Machine.DownloadableFonts) {
            string verifiedFontLicense = Path.Combine(content, spec.LicensePayloadPath.Replace('/', '\\'));
            if (!File.Exists(verifiedFontLicense) ||
                new FileInfo(verifiedFontLicense).Length != spec.LicenseBytes ||
                !String.Equals(Native.Sha256(verifiedFontLicense), spec.LicenseSha256, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The bundled Windows font license failed verification for " + spec.Id + ".");
            if (spec.Bytes <= 0 || String.IsNullOrEmpty(spec.Sha256) || spec.Urls == null || spec.Urls.Length < 2)
                throw new InvalidDataException("Downloadable Windows font metadata is incomplete for " + spec.Id + ".");
        }
        result.Add("font_licenses_verified", true);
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
        string action = "fresh-install";
        try { action = DescribeInstallAction(set, root, current); }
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
            { "action", action },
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

    static InstallerDialogOptions CreateDialogOptions(bool remove)
    {
        InstallerMode mode = InstallerMode.Install;
        string installedHint = null;
        if (remove) {
            mode = InstallerMode.Uninstall;
        }
        else {
            string root = Machine.InstallRoot;
            Dictionary<string, object> current = Json.ReadObject(Path.Combine(root, Machine.StateName));
            bool uninstallPending = File.Exists(Path.Combine(root, "uninstall-pending.json"));
            string installed = Json.Str(current, "current_install_set_payload_id");
            if (current != null && !uninstallPending && !String.IsNullOrEmpty(installed)) {
                if (String.Equals(installed, PayloadId, StringComparison.OrdinalIgnoreCase)) {
                    mode = InstallerMode.Repair;
                }
                else {
                    mode = InstallerMode.Upgrade;
                    installedHint = Short(installed);
                }
            }
        }
        return new InstallerDialogOptions {
            Mode = mode,
            ProductName = DisplayName,
            Version = Version,
            InstalledVersionHint = installedHint,
            AllowPreferenceSelection = !remove,
            ExistingAppearance = remove ? null : UserPreferences.Inspect(UserPreferences.DefaultConfigPath),
            Execute = delegate(InstallerUserChoice choice, Action<string> progress) {
                string output = Path.Combine(Path.GetTempPath(), "MaNongIme-Setup-" + Guid.NewGuid().ToString("N"));
                Directory.CreateDirectory(output);
                Outcome outcome = Execute(remove ? "Uninstall" : "Install", output, remove ? null : choice, progress);
                var ui = new InstallerUiResult();
                ui.Success = outcome.Code == 0 || outcome.Code == 2;
                ui.RebootScheduled = outcome.Code == 2;
                ui.LogPath = outcome.LogPath;
                ui.LaunchExecutable = outcome.SettingsExecutable;
                ui.Notes.AddRange(outcome.Notes);
                ui.StaleUserApps.AddRange(outcome.StaleUserApps);
                ui.StaleDllPaths.AddRange(outcome.StaleDllPaths);
                ui.StaleUserPids.AddRange(outcome.StaleUserPids);
                if (ui.RebootScheduled) {
                    ui.Summary = "输入法已注销，可立即安装新版本";
                    ui.Detail = "有极少数程序仍占用旧版组件，已登记在下次重启系统时自动删除。";
                }
                else if (!remove && outcome.DegradedToSystemFont) {
                    ui.Detail = "本地推理引擎已在后台就绪，已暂用系统自带微软雅黑作为候选字体。";
                }
                return ui;
            }
        };
    }
}
