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
            using (var window = new UninstallerWindow()) Application.Run(window);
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

    static int Execute(string output, Action<string> progress)
    {
        Log.Create(Path.Combine(output, "uninstall.log"));
        var result = new JObject { { "mode", "Uninstall" } };
        int code = 1;
        try {
            Log.Write("Uninstall as {0}", WindowsIdentity.GetCurrent().Name);
            code = RunUninstall(output, progress, result);
            return code;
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
    }

    static int RunUninstall(string output, Action<string> progress, JObject result)
    {
        string root = Machine.InstallRoot;
        Dictionary<string, object> state = Json.ReadObject(Path.Combine(root, Machine.StateName));
        string tool = Machine.FindTool(root, state);
        Startup.Snapshot startup = Startup.Capture(Startup.TaskName);
        result.Add("startup_before", startup.Describe());
        if (tool == null) {
            if (Directory.Exists(root)) throw new FileNotFoundException("找不到已安装的管理工具，无法安全卸载。");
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
            Tsf.Require(Native.Run(tool, new[] { "disable-current-user" }, 60000), "Current-user profile disablement failed");
            profileDisabled = true;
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

    sealed class UninstallerWindow : Form
    {
        readonly Label status = new Label();
        readonly Button action = new Button();
        readonly Button close = new Button();
        readonly ProgressBar bar = new ProgressBar();
        bool busy;

        public UninstallerWindow()
        {
            Text = "卸载" + DisplayName;
            ClientSize = new Size(580, 345); StartPosition = FormStartPosition.CenterScreen;
            FormBorderStyle = FormBorderStyle.FixedDialog; MaximizeBox = false;
            Font = new Font("Microsoft YaHei UI", 10F); BackColor = Color.FromArgb(250, 248, 244);
            var heading = new Label { Text = "卸载" + DisplayName, Location = new Point(28, 24), Size = new Size(520, 42), Font = new Font("Microsoft YaHei UI", 22F, FontStyle.Bold) };
            var detail = new Label { Location = new Point(30, 86), Size = new Size(515, 105), Text =
                "移除输入法注册和程序文件，保留你的个人学习数据。\n若应用正在占用输入法，请保存工作并关闭相关应用后重试。" };
            status.SetBounds(30, 196, 515, 56); status.Text = "准备卸载";
            bar.SetBounds(30, 258, 515, 6); bar.Visible = false;
            action.Text = "开始卸载"; action.SetBounds(325, 285, 105, 36);
            close.Text = "关闭"; close.SetBounds(445, 285, 100, 36); close.Click += delegate { Close(); };
            action.Click += delegate { RunOperation(); };
            FormClosing += delegate(object sender, FormClosingEventArgs e) { if (busy) e.Cancel = true; };
            Controls.AddRange(new Control[] { heading, detail, status, bar, action, close });
        }

        void RunOperation()
        {
            busy = true; action.Enabled = false; close.Enabled = false; bar.Visible = true; bar.Style = ProgressBarStyle.Marquee;
            string output = Path.Combine(Path.GetTempPath(), "MaNongIme-Uninstall-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(output);
            var worker = new BackgroundWorker(); worker.WorkerReportsProgress = true;
            worker.ProgressChanged += delegate(object sender, ProgressChangedEventArgs e) { status.Text = (string)e.UserState; };
            worker.DoWork += delegate(object sender, DoWorkEventArgs e) {
                e.Result = Execute(output, delegate(string message) { worker.ReportProgress(0, message); });
            };
            worker.RunWorkerCompleted += delegate(object sender, RunWorkerCompletedEventArgs e) {
                busy = false; close.Enabled = true; bar.Visible = false;
                int code = e.Error == null ? (int)e.Result : 1;
                if (e.Error == null && code == 0) {
                    status.Text = "卸载完成。个人学习数据已保留。";
                }
                else {
                    status.Text = e.Error == null && code == 3 ? "输入法已注销；请关闭占用它的应用后再次卸载。" : "操作未完成，请查看日志中的具体原因。";
                    action.Enabled = true;
                    MessageBox.Show((e.Error == null ? status.Text : e.Error.Message) + "\n\n日志：" + Path.Combine(output, "uninstall.log"), Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            };
            worker.RunWorkerAsync();
        }
    }
}
