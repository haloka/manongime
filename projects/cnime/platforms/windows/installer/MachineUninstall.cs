using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Principal;
using Microsoft.Win32;

// Shared machine-wide uninstall and identity helpers used by both Setup.exe and standalone
// MaNongIme-Uninstall.exe, without depending on Setup payload constants.
internal static partial class Machine
{
    internal const string ProductId = "CNIME-M0.1-ENGINEERING";
    internal const string MarkerName = ".cnime-m0-1-root.json";
    internal const string StateName = "install-state.json";
    internal const string EngineCurrentName = "engine-current.json";
    internal const string StateRollbackName = "install-state.rollback.json";
    internal const string EngineRollbackName = "engine-current.rollback.json";
    const string TipClsid = "{98CC7BDB-F291-488C-A132-845D403D5DF9}";
    const string CtfTipKey = @"SOFTWARE\Microsoft\CTF\TIP\{98CC7BDB-F291-488C-A132-845D403D5DF9}";
    const string ComClsidKey = @"SOFTWARE\Classes\CLSID\{98CC7BDB-F291-488C-A132-845D403D5DF9}";
    const string PendingDeletePrefix = ".pending-delete-";
    internal const string TipsDirName = "tips";
    internal const string TrashDirName = ".trash";

    internal sealed class DownloadableFontSpec
    {
        internal readonly string Id;
        internal readonly string DisplayName;
        internal readonly string FamilyName;
        internal readonly string[] Aliases;
        internal readonly string FileName;
        internal readonly string RegistryName;
        internal readonly long Bytes;
        internal readonly string Sha256;
        internal readonly bool IsOpenTypeCff;
        internal readonly string[] Urls;
        internal readonly string LicensePayloadPath;
        internal readonly string LicenseSubdir;
        internal readonly string LicenseRelativePath;
        internal readonly long LicenseBytes;
        internal readonly string LicenseSha256;

        internal DownloadableFontSpec(
            string id,
            string displayName,
            string familyName,
            string[] aliases,
            string fileName,
            string registryName,
            long bytes,
            string sha256,
            bool isOpenTypeCff,
            string[] urls,
            string licensePayloadPath,
            string licenseSubdir,
            string licenseRelativePath,
            long licenseBytes,
            string licenseSha256)
        {
            Id = id;
            DisplayName = displayName;
            FamilyName = familyName;
            Aliases = aliases;
            FileName = fileName;
            RegistryName = registryName;
            Bytes = bytes;
            Sha256 = sha256;
            IsOpenTypeCff = isOpenTypeCff;
            Urls = urls;
            LicensePayloadPath = licensePayloadPath;
            LicenseSubdir = licenseSubdir;
            LicenseRelativePath = licenseRelativePath;
            LicenseBytes = licenseBytes;
            LicenseSha256 = licenseSha256;
        }
    }

    internal static readonly DownloadableFontSpec[] DownloadableFonts = new DownloadableFontSpec[] {
        new DownloadableFontSpec(
            "lxgw-wenkai",
            "霞鹜文楷",
            "LXGW WenKai",
            new string[] { "LXGW WenKai", "霞鹜文楷", "霞鶩文楷" },
            "LXGWWenKai-Regular.ttf",
            "LXGW WenKai (TrueType)",
            25928940L,
            "2D73EEA94AD808999D90C0000C239A84A33B09D4BC6AB6C5B8BBF1EDA8A7FC8B",
            false,
            new string[] {
                "https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Regular.ttf",
                "https://gh-proxy.com/https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Regular.ttf"
            },
            "fonts/lxgw-wenkai-OFL.txt",
            "lxgw-wenkai",
            @"licenses\lxgw-wenkai\OFL.txt",
            5171L,
            "1A25E35DA1031C6C3436FDE545BB9CB5ACA954E9873AFE510C834B8B79BD21A0"
        ),
        new DownloadableFontSpec(
            "source-han-sans",
            "思源黑体",
            "Source Han Sans SC",
            new string[] { "Source Han Sans SC", "思源黑体", "Source Han Sans CN", "思源黑体 CN" },
            "SourceHanSansSC-Regular.otf",
            "Source Han Sans SC (OpenType)",
            16529832L,
            "F1D8611151880C6C336AABEAC4640EF434FA13CBFBF1FFE82D0A71B2A5637256",
            true,
            new string[] {
                "https://raw.githubusercontent.com/adobe-fonts/source-han-sans/2.005R/OTF/SimplifiedChinese/SourceHanSansSC-Regular.otf",
                "https://cdn.jsdelivr.net/gh/adobe-fonts/source-han-sans@2.005R/OTF/SimplifiedChinese/SourceHanSansSC-Regular.otf",
                "https://fastly.jsdelivr.net/gh/adobe-fonts/source-han-sans@2.005R/OTF/SimplifiedChinese/SourceHanSansSC-Regular.otf"
            },
            "fonts/source-han-sans-OFL.txt",
            "source-han-sans",
            @"licenses\source-han-sans\OFL.txt",
            4463L,
            "FCAC737E761EC63DBFBDCE11030A1780161920D80315EDBA9C8BEFF1C2BAC5A2"
        )
    };

    internal static DownloadableFontSpec FindDownloadableFont(string id)
    {
        if (String.IsNullOrEmpty(id)) return null;
        foreach (DownloadableFontSpec spec in DownloadableFonts) {
            if (String.Equals(spec.Id, id, StringComparison.OrdinalIgnoreCase)) return spec;
        }
        return null;
    }

    internal static bool HasValidFontHeader(byte[] header, bool openTypeCff)
    {
        if (header == null || header.Length < 4) return false;
        if (openTypeCff) {
            return header[0] == 0x4F && header[1] == 0x54 && header[2] == 0x54 && header[3] == 0x4F;
        }
        return (header[0] == 0x00 && header[1] == 0x01 && header[2] == 0x00 && header[3] == 0x00) ||
               (header[0] == 0x74 && header[1] == 0x72 && header[2] == 0x75 && header[3] == 0x65);
    }

    internal static void VerifyDownloadedFontFile(DownloadableFontSpec spec, string filePath)
    {
        if (spec == null) throw new ArgumentNullException("spec");
        if (String.IsNullOrEmpty(filePath) || !File.Exists(filePath))
            throw new FileNotFoundException("Downloaded font file is missing.", filePath ?? "");
        long actualLen = new FileInfo(filePath).Length;
        if (actualLen != spec.Bytes)
            throw new InvalidDataException("Downloaded font size mismatch for " + spec.Id + ": expected=" + spec.Bytes + " actual=" + actualLen);
        byte[] header = new byte[4];
        using (var stream = new FileStream(filePath, FileMode.Open, FileAccess.Read, FileShare.Read)) {
            if (stream.Read(header, 0, 4) != 4 || !HasValidFontHeader(header, spec.IsOpenTypeCff))
                throw new InvalidDataException("Downloaded font header is invalid for " + spec.Id + ".");
        }
        string actualSha = Native.Sha256(filePath);
        if (!String.Equals(actualSha, spec.Sha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Downloaded font SHA-256 mismatch for " + spec.Id + ".");
    }

    internal static string ProgramFiles { get { return Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles); } }
    internal static string InstallRoot { get { return Path.Combine(ProgramFiles, "MaNongIme"); } }
    internal static string SystemFontsDirectory
    {
        get
        {
            string fonts = Environment.GetFolderPath(Environment.SpecialFolder.Fonts);
            if (!String.IsNullOrEmpty(fonts)) return fonts;
            return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "Fonts");
        }
    }
    internal static string SystemFontPathFor(DownloadableFontSpec spec)
    {
        return Path.Combine(SystemFontsDirectory, spec.FileName);
    }

    internal static string Now() { return DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture); }

    internal static bool HasMachineRegistration()
    {
        try {
            using (RegistryKey hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64)) {
                using (RegistryKey com = hklm.OpenSubKey(ComClsidKey)) {
                    if (com != null) return true;
                }
                using (RegistryKey tip = hklm.OpenSubKey(CtfTipKey)) {
                    if (tip != null) return true;
                }
            }
        }
        catch (Exception) { }
        return false;
    }

    internal static bool ContainsOnlyTombstones(string root)
    {
        if (!Directory.Exists(root)) return true;
        foreach (string file in Directory.GetFiles(root)) {
            string name = Path.GetFileName(file);
            if (!String.Equals(name, "uninstall-pending.json", StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, StateRollbackName, StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, EngineRollbackName, StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, EngineCurrentName, StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, StateName, StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, MarkerName, StringComparison.OrdinalIgnoreCase)) {
                return false;
            }
        }
        foreach (string dir in Directory.GetDirectories(root)) {
            string name = Path.GetFileName(dir);
            if (String.Equals(name, "licenses", StringComparison.OrdinalIgnoreCase)) {
                if (!ContainsOnlyFontLicense(dir)) return false;
                continue;
            }
            if (String.Equals(name, TrashDirName, StringComparison.OrdinalIgnoreCase)) {
                continue;
            }
            if (!String.Equals(name, "versions", StringComparison.OrdinalIgnoreCase) &&
                !String.Equals(name, TipsDirName, StringComparison.OrdinalIgnoreCase)) return false;
            foreach (string child in Directory.GetDirectories(dir)) {
                if (!Path.GetFileName(child).StartsWith(PendingDeletePrefix, StringComparison.OrdinalIgnoreCase))
                    return false;
            }
            if (Directory.GetFiles(dir).Length > 0) return false;
        }
        return true;
    }

    static bool ContainsOnlyFontLicense(string licensesDir)
    {
        if (Directory.GetFiles(licensesDir).Length > 0) return false;
        foreach (string sub in Directory.GetDirectories(licensesDir)) {
            string subName = Path.GetFileName(sub);
            bool knownSub = false;
            foreach (DownloadableFontSpec spec in DownloadableFonts) {
                if (String.Equals(subName, spec.LicenseSubdir, StringComparison.OrdinalIgnoreCase)) {
                    knownSub = true;
                    break;
                }
            }
            if (!knownSub) return false;
            if (Directory.GetDirectories(sub).Length > 0) return false;
            foreach (string file in Directory.GetFiles(sub)) {
                if (!String.Equals(Path.GetFileName(file), "OFL.txt", StringComparison.OrdinalIgnoreCase)) return false;
            }
        }
        return true;
    }

    static bool RemoveFontLicense(string root)
    {
        bool clean = true;
        foreach (DownloadableFontSpec spec in DownloadableFonts) {
            string licenseFile = Path.Combine(root, spec.LicenseRelativePath);
            if (File.Exists(licenseFile)) {
                string validatedFile = Native.ChildPath(root, licenseFile);
                try { File.Delete(validatedFile); }
                catch (IOException error) {
                    Log.Write("Font license is in use; scheduling deletion on reboot: {0} ({1})", validatedFile, error.Message);
                    Native.ScheduleDeleteOnReboot(validatedFile);
                    clean = false;
                }
                catch (UnauthorizedAccessException error) {
                    Log.Write("Font license is locked; scheduling deletion on reboot: {0} ({1})", validatedFile, error.Message);
                    Native.ScheduleDeleteOnReboot(validatedFile);
                    clean = false;
                }
            }
            string sub = Path.Combine(root, "licenses", spec.LicenseSubdir);
            if (Directory.Exists(sub) && (!clean || IsEmpty(sub))) {
                string validatedSub = Native.ChildPath(root, sub);
                if (!clean) {
                    Native.ScheduleDeleteOnReboot(validatedSub);
                }
                else {
                    try { Directory.Delete(validatedSub); }
                    catch (IOException error) {
                        Log.Write("Font license folder is in use; scheduling deletion on reboot: {0} ({1})", validatedSub, error.Message);
                        Native.ScheduleDeleteOnReboot(validatedSub);
                        clean = false;
                    }
                    catch (UnauthorizedAccessException error) {
                        Log.Write("Font license folder is locked; scheduling deletion on reboot: {0} ({1})", validatedSub, error.Message);
                        Native.ScheduleDeleteOnReboot(validatedSub);
                        clean = false;
                    }
                }
            }
        }
        string licenses = Path.Combine(root, "licenses");
        if (Directory.Exists(licenses) && (!clean || IsEmpty(licenses))) {
            string validatedLicenses = Native.ChildPath(root, licenses);
            if (!clean) {
                Native.ScheduleDeleteOnReboot(validatedLicenses);
            }
            else {
                try { Directory.Delete(validatedLicenses); }
                catch (IOException error) {
                    Log.Write("Licenses folder is in use; scheduling deletion on reboot: {0} ({1})", validatedLicenses, error.Message);
                    Native.ScheduleDeleteOnReboot(validatedLicenses);
                    clean = false;
                }
                catch (UnauthorizedAccessException error) {
                    Log.Write("Licenses folder is locked; scheduling deletion on reboot: {0} ({1})", validatedLicenses, error.Message);
                    Native.ScheduleDeleteOnReboot(validatedLicenses);
                    clean = false;
                }
            }
        }
        return clean;
    }

    static void UnregisterViaRegistryFallback()
    {
        Log.Write("Registration tool was removed in an earlier pass; running built-in TSF/COM cleanup.");
        using (RegistryKey hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64)) {
            hklm.DeleteSubKeyTree(CtfTipKey, false);
            hklm.DeleteSubKeyTree(ComClsidKey, false);
        }
        if (HasMachineRegistration()) {
            throw new InvalidOperationException("Registration residue remains after fallback cleanup.");
        }
    }

    static bool ScheduleRemainingBottomUp(string root, string versions, string tips, string trashRoot)
    {
        bool allScheduled = true;
        foreach (string dir in new[] { versions, tips, trashRoot }) {
            if (String.IsNullOrEmpty(dir) || !Directory.Exists(dir)) continue;
            try {
                string validated = Native.ChildPath(root, dir);
                foreach (string file in Directory.GetFiles(validated, "*", SearchOption.AllDirectories)) {
                    if (!Native.ScheduleDeleteOnRebootOnce(file)) allScheduled = false;
                }
                string[] subdirs = Directory.GetDirectories(validated, "*", SearchOption.AllDirectories);
                Array.Sort(subdirs, delegate(string left, string right) { return right.Length.CompareTo(left.Length); });
                foreach (string sub in subdirs) {
                    if (!Native.ScheduleDeleteOnRebootOnce(sub)) allScheduled = false;
                }
                if (!Native.ScheduleDeleteOnRebootOnce(validated)) allScheduled = false;
            }
            catch (Exception error) {
                Log.Write("Could not schedule reboot cleanup for {0}: {1}", dir, error.Message);
                allScheduled = false;
            }
        }
        if (Directory.Exists(root) && !Native.ScheduleDeleteOnRebootOnce(root)) allScheduled = false;
        return allScheduled;
    }

    internal static void SweepTrash(string root)
    {
        if (String.IsNullOrEmpty(root) || !Directory.Exists(root)) return;
        string trashRoot = Path.Combine(root, TrashDirName);
        if (!Directory.Exists(trashRoot)) return;
        string validatedTrash = Native.ChildPath(root, trashRoot);
        try {
            foreach (string file in Directory.GetFiles(validatedTrash, "*", SearchOption.AllDirectories)) {
                try {
                    FileAttributes attrs = File.GetAttributes(file);
                    if ((attrs & FileAttributes.ReadOnly) != 0) File.SetAttributes(file, attrs & ~FileAttributes.ReadOnly);
                    File.Delete(file);
                }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
            string[] subdirs = Directory.GetDirectories(validatedTrash, "*", SearchOption.AllDirectories);
            Array.Sort(subdirs, delegate(string left, string right) { return right.Length.CompareTo(left.Length); });
            foreach (string sub in subdirs) {
                try {
                    if (Directory.Exists(sub) && IsEmpty(sub)) Directory.Delete(sub);
                }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
            if (Directory.Exists(validatedTrash) && IsEmpty(validatedTrash)) Directory.Delete(validatedTrash);
        }
        catch (Exception error) {
            Log.Write("Trash sweep warning for {0}: {1}", validatedTrash, error.Message);
        }
    }

    // Deletes all unlocked files immediately and moves any mapped DLL individually into .trash
    // (NTFS allows moving a mapped file on the same volume, freeing the version directory at once).
    internal static bool EvictDirectoryTree(string root, string targetDir, string trashRoot, out List<string> trashedFiles)
    {
        trashedFiles = new List<string>();
        if (!Directory.Exists(targetDir)) return true;
        string validatedTarget = Native.ChildPath(root, targetDir);
        string validatedTrash = Native.ChildPath(root, trashRoot);
        foreach (string file in Directory.GetFiles(validatedTarget, "*", SearchOption.AllDirectories)) {
            string validatedFile = Native.ChildPath(validatedTarget, file);
            try {
                FileAttributes attrs = File.GetAttributes(validatedFile);
                if ((attrs & FileAttributes.ReadOnly) != 0) File.SetAttributes(validatedFile, attrs & ~FileAttributes.ReadOnly);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            try {
                File.Delete(validatedFile);
            }
            catch (IOException) {
                MoveLockedFileToTrash(validatedFile, validatedTrash, trashedFiles);
            }
            catch (UnauthorizedAccessException) {
                MoveLockedFileToTrash(validatedFile, validatedTrash, trashedFiles);
            }
        }
        string[] subdirs = Directory.GetDirectories(validatedTarget, "*", SearchOption.AllDirectories);
        Array.Sort(subdirs, delegate(string left, string right) { return right.Length.CompareTo(left.Length); });
        foreach (string sub in subdirs) {
            try {
                if (Directory.Exists(sub) && IsEmpty(sub)) Directory.Delete(sub);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        try {
            if (Directory.Exists(validatedTarget) && IsEmpty(validatedTarget)) Directory.Delete(validatedTarget);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        return !Directory.Exists(validatedTarget);
    }

    static void MoveLockedFileToTrash(string validatedFile, string validatedTrash, List<string> trashedFiles)
    {
        string slotDir = Native.ChildPath(validatedTrash, Path.Combine(validatedTrash, Guid.NewGuid().ToString("N")));
        bool moved = false;
        string trashFile = null;
        try {
            Directory.CreateDirectory(slotDir);
            trashFile = Native.ChildPath(slotDir, Path.Combine(slotDir, Path.GetFileName(validatedFile)));
            File.Move(validatedFile, trashFile);
            moved = true;
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        if (moved) {
            trashedFiles.Add(trashFile);
            Native.ScheduleDeleteOnRebootOnce(trashFile);
            Native.ScheduleDeleteOnRebootOnce(slotDir);
            return;
        }
        try {
            if (Directory.Exists(slotDir) && IsEmpty(slotDir)) Directory.Delete(slotDir);
        }
        catch (Exception) { }
        trashedFiles.Add(validatedFile);
        Native.ScheduleDeleteOnRebootOnce(validatedFile);
    }

    internal static int Uninstall()
    {
        RequireAdministrator();
        string root = SafeRoot(InstallRoot);
        string markerPath = Path.Combine(root, MarkerName);
        string statePath = Path.Combine(root, StateName);
        string versions = Path.Combine(root, "versions");
        string tips = Path.Combine(root, TipsDirName);
        string trashRoot = Path.Combine(root, TrashDirName);
        Dictionary<string, object> marker = Json.ReadObject(markerPath);
        Dictionary<string, object> state = Json.ReadObject(statePath);
        bool dirExists = Directory.Exists(root);
        bool tombstoneOnly = dirExists && ContainsOnlyTombstones(root);
        if (dirExists) {
            if (marker == null && !tombstoneOnly)
                throw new InvalidOperationException("Refusing to delete an unmarked directory: " + root);
            if (marker != null && Json.Str(marker, "product_id") != ProductId)
                throw new InvalidOperationException("InstallRoot belongs to a different product: " + root);
        }
        string tool = FindTool(root, state);
        if (tool != null) {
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
        }
        else if (HasMachineRegistration()) {
            UnregisterViaRegistryFallback();
        }
        else {
            Log.Write("No registration tool and no machine registration remain; cleaning residual state.");
        }
        if (!dirExists) return 0;

        SweepTrash(root);
        var pending = new List<string>();
        foreach (string container in new[] { versions, tips }) {
            if (!Directory.Exists(container)) continue;
            foreach (string entry in Directory.GetDirectories(container)) {
                List<string> trashed;
                if (!EvictDirectoryTree(root, Native.ChildPath(container, entry), trashRoot, out trashed)) {
                    pending.Add(entry);
                }
                foreach (string item in trashed) Log.Write("Locked file moved to trash; deletion scheduled on reboot: {0}", item);
            }
            if (IsEmpty(container)) {
                try { Directory.Delete(Native.ChildPath(root, container)); }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
        }
        foreach (string name in new[] { "uninstall-pending.json", StateRollbackName, EngineRollbackName, EngineCurrentName, StateName, MarkerName }) {
            string file = Path.Combine(root, name);
            if (File.Exists(file)) File.Delete(Native.ChildPath(root, file));
        }
        bool licenseClean = RemoveFontLicense(root);
        SweepTrash(root);
        bool hasTrash = Directory.Exists(trashRoot);
        bool hasVersions = Directory.Exists(versions);
        bool hasTips = Directory.Exists(tips);
        if (pending.Count > 0 || !licenseClean || hasTrash || hasVersions || hasTips) {
            bool scheduled = ScheduleRemainingBottomUp(root, versions, tips, trashRoot);
            Log.Write("Reboot deletion scheduled: {0}", scheduled);
            return 2;
        }
        if (IsEmpty(root)) Directory.Delete(root);
        else Log.Write("Unexpected files remain under {0}; the directory was not deleted recursively.", root);
        return 0;
    }

    internal static string FindTool(string root, Dictionary<string, object> state)
    {
        string tool = Json.Str(state, "current_tool");
        if (!String.IsNullOrEmpty(tool) && File.Exists(tool)) return Native.ChildPath(root, tool);
        string previousTool = Json.Str(state, "previous_tool");
        if (!String.IsNullOrEmpty(previousTool) && File.Exists(previousTool)) return Native.ChildPath(root, previousTool);
        string versions = Path.Combine(root, "versions");
        if (!Directory.Exists(versions)) return null;
        FileInfo newest = null;
        foreach (string name in new[] { "cnime-tipctl.exe", "MaNongImeControl.exe" }) {
            foreach (string file in Directory.GetFiles(versions, name, SearchOption.AllDirectories)) {
                if (file.IndexOf(PendingDeletePrefix, StringComparison.OrdinalIgnoreCase) >= 0) continue;
                var info = new FileInfo(file);
                if (newest == null || info.LastWriteTimeUtc > newest.LastWriteTimeUtc) newest = info;
            }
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
