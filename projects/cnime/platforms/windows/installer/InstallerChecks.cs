using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Threading;

// Isolated checks of Setup.exe's per-user steps (docs/124), compiled by check-windows-installer.ps1
// with the build's Setup.generated.cs. A test task name, endpoint scope, data directory and
// shortcut stand in for the real ones, so the input method in use is not touched.
//   InstallerChecks.exe INSTALL_ROOT OUTPUT_DIRECTORY [EXTRACTED_INSTALL_SET]
// INSTALL_ROOT holds hard links and is never written to; EXTRACTED_INSTALL_SET, a copy that
// Setup.exe --verify extracted, is altered and restored to check that verification notices.
internal static class InstallerChecks
{
    delegate object Step();

    static readonly JObject Checks = new JObject();
    static bool passed = true;

    [STAThread]
    static int Main(string[] args)
    {
        Native.RestrictDllSearch();
        if (args.Length != 2 && args.Length != 3) {
            Console.Error.WriteLine("Usage: InstallerChecks.exe INSTALL_ROOT OUTPUT_DIRECTORY [EXTRACTED_INSTALL_SET]");
            return 2;
        }
        string root = Native.FullPath(args[0]);
        string output = Native.FullPath(args[1]);
        Directory.CreateDirectory(output);
        Log.Create(Path.Combine(output, "checks.log"));
        string versionDirectory = Path.Combine(root, "versions", Setup.PayloadId);
        InstallSet set = null;
        Check("install_set_verified", delegate {
            set = new InstallSet(File.ReadAllBytes(Path.Combine(versionDirectory, InstallSet.ManifestName)), Setup.InstallSetManifestSha256, Setup.PayloadId);
            set.Verify(versionDirectory);
            // An extra file is refused; the copy is hard-linked, so nothing is modified in place.
            string extra = Path.Combine(versionDirectory, "unexpected.txt");
            File.WriteAllText(extra, "extra");
            try {
                set.Verify(versionDirectory);
                throw new InvalidOperationException("Verify accepted an unexpected file.");
            }
            catch (InvalidDataException) { }
            finally { File.Delete(extra); }
            return true;
        });
        if (set == null) return Finish(output);
        if (args.Length == 3) {
            string extracted = Native.FullPath(args[2]);
            Check("altered_file_rejected", delegate {
                set.Verify(extracted);
                string file = Path.Combine(extracted, "candidate-skin.json");
                byte[] original = File.ReadAllBytes(file);
                byte[] altered = (byte[])original.Clone();
                altered[altered.Length - 1] ^= 0x20;
                File.WriteAllBytes(file, altered);
                try {
                    set.Verify(extracted);
                    throw new InvalidOperationException("Verify accepted an altered file.");
                }
                catch (InvalidDataException) { }
                finally { File.WriteAllBytes(file, original); }
                set.Verify(extracted);
                return true;
            });
        }
        Check("engine_current_written", delegate {
            string path = Path.Combine(root, Machine.EngineCurrentName);
            Json.WriteAtomically(path, Machine.EngineCurrent(root, versionDirectory, set, null));
            Machine.CheckEngineCurrent(root, path, versionDirectory, set);
            return path;
        });
        Check("launch_arguments", delegate { return Hosts.LaunchArguments(root, versionDirectory, set, UserData.Directory_); });
        Check("host_stop_not_installed", delegate {
            JObject stop = Hosts.Stop(Path.Combine(output, "missing-host.exe"));
            Require(Json.Write(stop).Contains("host-not-installed"), "Stopping a missing host should do nothing.");
            return stop;
        });
        CheckTask(root, output, versionDirectory, set);
        CheckRestoreOfInstalledTask();
        Check("shortcut", delegate {
            string file = Path.Combine(output, "设置.lnk");
            string target = Path.Combine(versionDirectory, set.Has("MaNongIme.exe") ? "MaNongIme.exe" : "cnime-settings.exe");
            Shortcut.Write(file, target, versionDirectory);
            string read = Shortcut.Target(file);
            Require(Native.SamePath(read, target), "The shortcut points at " + read);
            return read;
        });
        Check("user_data_directory", delegate {
            string expected = Path.Combine(UserData.LocalAppData, "MaNongIme");
            Require(Native.SamePath(UserData.Directory_, expected), "Unexpected user data directory: " + UserData.Directory_);
            return UserData.Directory_;
        });
        Check("language_list_read", delegate { return new JObject { { "tip_present", UserLanguage.TipPresent() } }; });
        Check("loaded_tip_scan", delegate {
            JObject scan = TipScan.Scan(Path.Combine(versionDirectory, set.TipName));
            return new JObject { { "stale_host_names", TipScan.StaleNames(scan) } };
        });
        return Finish(output);
    }

    // The logon task runs the launcher, which starts the host and waits for its ready line.
    static void CheckTask(string root, string output, string versionDirectory, InstallSet set)
    {
        string scope = "installer-check-" + Guid.NewGuid().ToString("N").Substring(0, 12);
        string task = "MaNongImeInstallerCheck-" + scope.Substring(16);
        string runtime = Path.Combine(versionDirectory, "model-runtime");
        string hostPath = Path.Combine(runtime, set.HostName);
        string state = Path.Combine(output, "state");
        string stdout = Path.Combine(output, @"logs\model-host.stdout.log");
        Directory.CreateDirectory(state);
        List<string> host = Hosts.LaunchArguments(root, versionDirectory, set, state);
        // One supervisor per session and the user's own is running, so the check starts the worker.
        int supervise = host.IndexOf("--supervise");
        if (supervise >= 0) host.RemoveRange(supervise, 2);
        host.AddRange(new[] { "--test-endpoint-scope", scope });
        var arguments = new List<string> { "--stdout", stdout, "--stderr", Path.Combine(output, @"logs\model-host.stderr.log"), "--" };
        arguments.AddRange(host);
        string line = Native.JoinArguments(arguments);
        Startup.Snapshot before = Startup.Capture(task);
        if (before.Tasks[task] != null || before.Run[task] != null) throw new InvalidOperationException("The test task name is in use: " + task);
        try {
            Check("task_registered", delegate {
                Startup.Register(task, Path.Combine(runtime, "MaNongImeLauncher.exe"), line, runtime);
                return new JObject { { "name", task }, { "action", Startup.Action(Startup.TaskXml(task)) } };
            });
            Check("task_started_host_ready", delegate { return Startup.StartAndWait(task, hostPath, stdout, 60000); });
            Check("task_running_after_ready", delegate {
                Require(Startup.TaskRunning(task), "The task is not running while its host is.");
                return true;
            });
            Startup.Snapshot registered = Startup.Capture(task);
            Check("host_shutdown_ends_task", delegate {
                ProcessResult shutdown = Native.Run(hostPath, new[] { "--shutdown-existing", "true", "--accept-timeout-ms", "500", "--io-timeout-ms", "500", "--test-endpoint-scope", scope }, 30000);
                Require(shutdown.ExitCode == 0, "Shutdown exited with " + shutdown.ExitCode + ": " + shutdown.Output);
                Require(WaitFor(delegate { return Hosts.Owned(hostPath).Count == 0 && !Startup.TaskRunning(task); }, 15000), "The host or the launcher did not exit.");
                return true;
            });
            Check("restore_removes_new_task", delegate {
                Startup.Restore(before);
                Require(Startup.TaskXml(task) == null && Startup.RunValue(task) == null, "The restored state still has the task.");
                return true;
            });
            Check("restore_reregisters_saved_task", delegate {
                Startup.Restore(registered);
                string[] action = Startup.Action(Startup.TaskXml(task));
                Require(action[1] == line, "The re-registered task has different arguments.");
                return true;
            });
            Check("run_value_restored", delegate {
                // A Run value of the test name, as CNIME-M0.1 used before its logon task.
                const string command = "\"C:\\MaNongImeInstallerCheck\\missing.exe\" --never-runs";
                Startup.Snapshot withRun = Startup.Capture(task);
                withRun.Run[task] = command;
                Startup.Restore(withRun);
                Require(Startup.RunValue(task) == command, "The Run value was not restored.");
                Startup.Remove(task);
                Require(Startup.RunValue(task) == null && Startup.TaskXml(task) == null, "Remove left startup entries.");
                return true;
            });
        }
        finally {
            try { Startup.Remove(task); }
            catch (Exception error) { Log.Write("Cleanup of {0} failed: {1}", task, error); passed = false; }
            foreach (Process leftover in Hosts.Owned(hostPath)) {
                try { leftover.Kill(); }
                catch (Exception) { }
            }
        }
    }

    // A rollback re-registers the XML that Register-ScheduledTask created before docs/124. The
    // check registers that XML under a test name and deletes it at once; the real task is only read.
    static void CheckRestoreOfInstalledTask()
    {
        string xml = Startup.TaskXml(Startup.TaskName);
        if (xml == null) {
            Checks.Add("restore_installed_task_xml", "skipped: no " + Startup.TaskName + " task here");
            return;
        }
        string task = "MaNongImeInstallerCheck-" + Guid.NewGuid().ToString("N").Substring(0, 12);
        Startup.Snapshot copy = Startup.Capture(task);
        // Restoring under its own name, the saved URI matches the task; so it does here.
        copy.Tasks[task] = xml.Replace("<URI>\\" + Startup.TaskName + "</URI>", "<URI>\\" + task + "</URI>");
        try {
            Check("restore_installed_task_xml", delegate {
                Startup.Restore(copy);
                Require(Startup.Action(Startup.TaskXml(task))[1] == Startup.Action(xml)[1], "The restored task has different arguments.");
                Require(!Startup.TaskRunning(task), "Registering the task started it.");
                return true;
            });
        }
        finally {
            try { Startup.Remove(task); }
            catch (Exception error) { Log.Write("Cleanup of {0} failed: {1}", task, error); passed = false; }
        }
    }

    static bool WaitFor(Func<bool> condition, int timeoutMilliseconds)
    {
        DateTime deadline = DateTime.UtcNow.AddMilliseconds(timeoutMilliseconds);
        while (!condition()) {
            if (DateTime.UtcNow >= deadline) return false;
            Thread.Sleep(100);
        }
        return true;
    }

    static void Check(string name, Step step)
    {
        try { Checks.Add(name, step()); }
        catch (Exception error) {
            Log.Write("{0} failed: {1}", name, error);
            Checks.Add(name, new JObject { { "error", error.GetType().Name + ": " + error.Message } });
            passed = false;
        }
    }

    static void Require(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }

    static int Finish(string output)
    {
        var result = new JObject {
            { "schema", "cnime-windows-installer-checks-v1" },
            { "passed", passed },
            { "payload_id", Setup.PayloadId },
            { "version", Setup.Version },
            { "checks", Checks } };
        string text = Json.Write(result);
        File.WriteAllText(Path.Combine(output, "result.json"), text + Environment.NewLine, new UTF8Encoding(false));
        Console.WriteLine(text);
        return passed ? 0 : 1;
    }
}
