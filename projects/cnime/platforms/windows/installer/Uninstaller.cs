using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Reflection;
using System.Security.Principal;
using System.Text;
using System.Windows.Forms;
using Microsoft.Win32;

// Standalone payload-free uninstaller. Built independently of Setup.exe's payload constants so it
// can be compiled and Authenticode-signed in the same first pass as the Rust binaries.
internal static class Uninstaller
{
    const string RegistryPath = @"Software\Microsoft\Windows\CurrentVersion\Uninstall\MaNongImeSnapshot";
    const string DisplayName = "当码农想要个输入法";

    [STAThread]
    static int Main(string[] args)
    {
        Native.RestrictDllSearch();
        if (args.Length == 3 && args[0] == "--machine" && args[1] == "uninstall") return ElevatedUninstall(args[2]);
        Application.EnableVisualStyles();
        Application.SetCompatibleTextRenderingDefault(false);
        try {
            if (args.Length > 1 || (args.Length == 1 && args[0] != "--uninstall"))
                throw new ArgumentException("Usage: MaNongIme-Uninstall.exe [--uninstall]");
            using (var window = new InstallerDialog(CreateDialogOptions())) Application.Run(window);
            return 0;
        }
        catch (Exception error) {
            MessageBox.Show(error.Message, "卸载" + DisplayName, MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }

    static int ElevatedUninstall(string log)
    {
        try {
            Log.Create(log);
            Log.Write("Elevated uninstall as {0}", WindowsIdentity.GetCurrent().Name);
            return Machine.Uninstall();
        }
        catch (Exception error) {
            Log.Write("Elevated uninstall failed: {0}", error);
            return 1;
        }
    }

    static int RunElevatedUninstall(string log)
    {
        var info = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--machine uninstall " + Native.Quote(log));
        info.UseShellExecute = true;
        info.Verb = "runas";
        info.WindowStyle = ProcessWindowStyle.Hidden;
        try {
            using (Process child = Process.Start(info)) {
                child.WaitForExit();
                Log.Write("Elevated uninstall exited with {0}; its log is {1}", child.ExitCode, log);
                return child.ExitCode;
            }
        }
        catch (Win32Exception error) {
            if (error.NativeErrorCode == 1223) throw new OperationCanceledException("没有获得管理员授权，系统部分未改动。");
            throw;
        }
    }

    static bool WasRunning(JObject stop)
    {
        if (stop == null) return false;
        foreach (KeyValuePair<string, object> field in stop.Fields) if (field.Key == "was_running") return (bool)field.Value;
        return false;
    }

    static void StopInstalledHosts(string root, Dictionary<string, object> state, JObject result, out JObject stop)
    {
        stop = null;
        string recordedHost = Json.Str(state, "current_model_host");
        if (!String.IsNullOrEmpty(recordedHost) && File.Exists(recordedHost)) {
            stop = Hosts.Stop(recordedHost);
            result.Add("host_stop", stop);
            return;
        }
        string versions = Path.Combine(root, "versions");
        string fallback = null;
        if (Directory.Exists(versions)) {
            foreach (string exeName in new[] { "MaNongImeHost.exe", "ime-host-windows.exe" }) {
                foreach (string exe in Directory.GetFiles(versions, exeName, SearchOption.AllDirectories)) {
                    if (exe.IndexOf(".pending-delete-", StringComparison.OrdinalIgnoreCase) < 0 &&
                        exe.IndexOf("\\" + Machine.TrashDirName + "\\", StringComparison.OrdinalIgnoreCase) < 0) {
                        stop = Hosts.Stop(exe);
                        result.Add("host_stop", stop);
                        return;
                    }
                    if (fallback == null) fallback = exe;
                }
            }
        }
        stop = Hosts.Stop(fallback ?? recordedHost);
        result.Add("host_stop", stop);
    }

    static int RunUninstall(string output, Action<string> progress, JObject result, List<string> notes)
    {
        string root = Machine.InstallRoot;
        Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string tool = Machine.FindTool(root, state);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        if (tool == null && !Directory.Exists(root) && !Machine.HasMachineRegistration()) {
            progress("正在清理用户启动项与快捷方式…");
            Startup.Remove(Startup.TaskName);
            Shortcut.Remove();
            Registry.CurrentUser.DeleteSubKeyTree(RegistryPath, false);
            result.Add("status", "not-installed");
            return 0;
        }
        progress("正在停止输入引擎…");
        JObject stop;
        StopInstalledHosts(root, state, result, out stop);
        Startup.Remove(Startup.TaskName);
        bool profileEnabled = tool != null && Json.True(Tsf.Status(tool), "profile_enabled");
        bool tipPresent = UserLanguage.TipPresent();
        bool profileDisabled = false;
        int code;
        try {
            if (tool != null) {
                Tsf.Require(Native.Run(tool, new[] { "disable-current-user" }, 60000), "Current-user profile disablement failed");
                profileDisabled = true;
            }
            try { result.Add("user_language", UserLanguage.Set(false)); }
            catch (Exception error) {
                Log.Write("Could not remove the input method from the language list: {0}", error);
                result.Add("user_language_error", error.Message);
            }
            progress("正在移除系统注册和程序文件；请在管理员确认窗口中选择“是”…");
            code = RunElevatedUninstall(Path.Combine(output, "machine.log"));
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
                notes.Add("输入法已注销并可立即重装新版；个别正被桌面窗口占用的 DLL 将在下次重启 Windows 后自动删除。");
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

    static InstallerDialogOptions CreateDialogOptions()
    {
        return new InstallerDialogOptions {
            Mode = InstallerMode.Uninstall,
            ProductName = DisplayName,
            Version = "",
            Execute = delegate(InstallerUserChoice choice, Action<string> progress) {
                string output = Path.Combine(Path.GetTempPath(), "MaNongIme-Uninstall-" + Guid.NewGuid().ToString("N"));
                Directory.CreateDirectory(output);
                var notes = new List<string>();
                string logPath = Path.Combine(output, "uninstall.log");
                Log.Create(logPath);
                var result = new JObject { { "mode", "Uninstall" } };
                int code = 1;
                try {
                    Log.Write("Uninstall as {0}", WindowsIdentity.GetCurrent().Name);
                    code = RunUninstall(output, progress, result, notes);
                }
                catch (Exception error) {
                    Log.Write("Uninstall failed: {0}", error);
                    result.Add("error", error.Message);
                    throw;
                }
                finally {
                    result.Add("exit_code", code);
                    try { File.WriteAllText(Path.Combine(output, "result.json"), Json.Write(result) + Environment.NewLine, new UTF8Encoding(false)); }
                    catch (IOException) { }
                }
                var ui = new InstallerUiResult();
                ui.Success = code == 0 || code == 2;
                ui.RebootScheduled = code == 2;
                ui.LogPath = logPath;
                ui.Notes.AddRange(notes);
                if (ui.RebootScheduled) {
                    ui.Summary = "输入法已注销，可立即安装新版本";
                    ui.Detail = "有极少数程序仍占用旧版组件，已登记在下次重启系统时自动删除。";
                }
                return ui;
            }
        };
    }
}
