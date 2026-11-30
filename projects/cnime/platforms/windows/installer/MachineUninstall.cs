using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Principal;

// Shared machine-wide uninstall and identity helpers used by both Setup.exe and standalone
// MaNongIme-Uninstall.exe, without depending on Setup payload constants.
internal static partial class Machine
{
    internal const string ProductId = "CNIME-M0.1-ENGINEERING";
    internal const string MarkerName = ".cnime-m0-1-root.json";
    internal const string StateName = "install-state.json";
    internal const string EngineCurrentName = "engine-current.json";
    const string TipClsid = "{98CC7BDB-F291-488C-A132-845D403D5DF9}";
    const string PendingDeletePrefix = ".pending-delete-";

    internal static string ProgramFiles { get { return Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles); } }
    internal static string InstallRoot { get { return Path.Combine(ProgramFiles, "MaNongIme"); } }

    internal static string Now() { return DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture); }

    internal static int Uninstall()
    {
        RequireAdministrator();
        string root = SafeRoot(InstallRoot);
        string markerPath = Path.Combine(root, MarkerName);
        string statePath = Path.Combine(root, StateName);
        string versions = Path.Combine(root, "versions");
        Dictionary<string, object> marker = Json.ReadObject(markerPath);
        Dictionary<string, object> state = Json.ReadObject(statePath);
        if (Directory.Exists(root)) {
            if (marker == null) throw new InvalidOperationException("Refusing to delete an unmarked directory: " + root);
            if (Json.Str(marker, "product_id") != ProductId) throw new InvalidOperationException("InstallRoot belongs to a different product: " + root);
        }
        string tool = FindTool(root, state);
        if (tool == null) throw new FileNotFoundException("The installed registration tool was not found.");
        Dictionary<string, object> before = Tsf.Status(tool);
        string rollbackDll = Json.True(before, "com") && File.Exists(Json.Str(before, "path") ?? "") ? Json.Str(before, "path") : null;
        try {
            Tsf.Require(Native.Run(tool, new[] { "unregister" }, 120000), "TSF unregister failed; files were not removed");
            if (Tsf.HasRegistration(Tsf.Status(tool))) throw new InvalidOperationException("Registration residue remains; files were not removed");
        }
        catch (Exception error) {
            Log.Write("Unregistration failed: {0}", error.Message);
            if (rollbackDll != null) {
                try { Tsf.Require(Native.Run(tool, new[] { "register", "--dll", rollbackDll }, 120000), "Registration rollback failed"); }
                catch (Exception rollbackError) { Log.Write("Could not restore the machine registration: {0}", rollbackError.Message); }
            }
            throw;
        }
        if (!Directory.Exists(root)) return 0;

        var pending = new List<string>();
        if (Directory.Exists(versions)) {
            foreach (string version in Directory.GetDirectories(versions)) {
                string left = RemoveVersionDirectory(versions, Native.ChildPath(versions, version));
                if (left != null) pending.Add(left);
            }
        }
        if (pending.Count > 0) {
            Json.WriteAtomically(Path.Combine(root, "uninstall-pending.json"), new JObject {
                { "product_id", ProductId },
                { "unregistered_utc", Now() },
                { "locked_versions", pending },
                { "action", "Close applications that still use MaNongIme, then run the uninstaller again." } });
            foreach (string left in pending) Log.Write("Still loaded; left in place: {0}", left);
            return 3;
        }
        foreach (string name in new[] { "uninstall-pending.json", EngineCurrentName, StateName, MarkerName }) {
            string file = Path.Combine(root, name);
            if (File.Exists(file)) File.Delete(Native.ChildPath(root, file));
        }
        if (Directory.Exists(versions)) Directory.Delete(Native.ChildPath(root, versions));
        if (IsEmpty(root)) Directory.Delete(root);
        else Log.Write("Unexpected files remain under {0}; the directory was not deleted recursively.", root);
        return 0;
    }

    internal static string FindTool(string root, Dictionary<string, object> state)
    {
        string tool = Json.Str(state, "current_tool");
        if (!String.IsNullOrEmpty(tool) && File.Exists(tool)) return Native.ChildPath(root, tool);
        string versions = Path.Combine(root, "versions");
        if (!Directory.Exists(versions)) return null;
        FileInfo newest = null;
        foreach (string file in Directory.GetFiles(versions, "cnime-tipctl.exe", SearchOption.AllDirectories)) {
            var info = new FileInfo(file);
            if (newest == null || info.LastWriteTimeUtc > newest.LastWriteTimeUtc) newest = info;
        }
        return newest == null ? null : newest.FullName;
    }

    // A directory rename is all-or-nothing; only a detached tombstone may be partially removed.
    internal static string RemoveVersionDirectory(string parent, string path)
    {
        if (!Directory.Exists(path)) return null;
        string validated = Native.ChildPath(parent, path);
        string name = Path.GetFileName(validated);
        string tombstone = validated;
        if (!name.StartsWith(PendingDeletePrefix, StringComparison.OrdinalIgnoreCase)) {
            tombstone = Native.ChildPath(parent, Path.Combine(parent, PendingDeletePrefix + name + "-" + Guid.NewGuid().ToString("N")));
            try { Directory.Move(validated, tombstone); }
            catch (IOException) { return validated; }
            catch (UnauthorizedAccessException) { return validated; }
        }
        try { Directory.Delete(tombstone, true); return null; }
        catch (IOException) { return tombstone; }
        catch (UnauthorizedAccessException) { return tombstone; }
    }

    static bool IsEmpty(string directory)
    {
        using (IEnumerator<string> entries = Directory.EnumerateFileSystemEntries(directory).GetEnumerator()) return !entries.MoveNext();
    }

    static string SafeRoot(string path)
    {
        string full = Native.FullPath(path);
        Native.ChildPath(ProgramFiles, full);
        if (Native.FullPath(Path.GetPathRoot(full)) == full) throw new InvalidOperationException("Refusing to use a drive root: " + full);
        return full;
    }

    static void RequireAdministrator()
    {
        if (!new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
            throw new UnauthorizedAccessException("Administrator rights are required to deploy under Program Files and register TSF.");
    }
}

// MaNongImeControl.exe (cnime-tipctl) wrappers shared by both halves.
internal static class Tsf
{
    internal static Dictionary<string, object> Status(string tool)
    {
        ProcessResult result = Native.Run(tool, new[] { "status", "--json" }, 60000);
        if (result.ExitCode != 0) throw new InvalidOperationException("Registration status failed with exit code " + result.ExitCode);
        return Json.ParseObject(result.Output);
    }

    internal static bool HasRegistration(Dictionary<string, object> status)
    {
        foreach (string field in new[] { "com", "profile", "profile_default_enabled", "profile_enabled", "category_keyboard",
            "category_display_attribute", "category_ui_element", "category_immersive" })
            if (Json.True(status, field)) return true;
        return false;
    }

    internal static void Require(ProcessResult result, string message)
    {
        if (result.ExitCode != 0) throw new InvalidOperationException(message + " (exit code " + result.ExitCode + "). " + result.Output);
    }
}
