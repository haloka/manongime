using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Windows.Forms;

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
        if (args.Length == 2 && args[0] == "--unit") {
            string unitOutput = Native.FullPath(args[1]);
            Directory.CreateDirectory(unitOutput);
            Log.Create(Path.Combine(unitOutput, "checks.log"));
            RunUnitChecks(unitOutput);
            return Finish(unitOutput);
        }
        if (args.Length != 2 && args.Length != 3) {
            Console.Error.WriteLine("Usage: InstallerChecks.exe [--unit OUTPUT_DIRECTORY | INSTALL_ROOT OUTPUT_DIRECTORY [EXTRACTED_INSTALL_SET]]");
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
            string tipPath = Path.Combine(versionDirectory, set.TipName);
            JObject scan = TipScan.Scan(tipPath, File.Exists(tipPath) ? Native.Sha256(tipPath) : null);
            return new JObject {
                { "stale_host_names", TipScan.StaleNames(scan) },
                { "stale_user_apps", TipScan.StaleUserAppNames(scan) },
                { "stale_shell_hosts", TipScan.StaleShellHostNames(scan) }
            };
        });
        RunUnitChecks(output);
        return Finish(output);
    }

    static void RunUnitChecks(string output)
    {
        Check("format_short_version", delegate {
            Require(InstallerDialog.FormatShortVersion("v2.0.0-alpha") == "v2.0.0-alpha", "Release tag v2.0.0-alpha must not double-prefix or split.");
            Require(InstallerDialog.FormatShortVersion("V1.3.4-rc.1") == "v1.3.4-rc.1", "Uppercase V release tag must normalize cleanly.");
            Require(InstallerDialog.FormatShortVersion("v0.9") == "v0.9", "Short release tag v0.9 must be preserved.");
            Require(InstallerDialog.FormatShortVersion("2.0.0-alpha") == "v2.0.0-alpha", "Bare semver must receive single v prefix.");
            Require(InstallerDialog.FormatShortVersion("0.0.0-ci") == "v0.0.0-ci", "CI version must receive single v prefix.");
            Require(InstallerDialog.FormatShortVersion("2026.12.28-238AAAEA79B9") == "v2026.12.28 · 238aaaea", "Local date-hash version must keep compact display.");
            Require(InstallerDialog.FormatShortVersion("2026.12.12-test0001") == "v2026.12.12 · test0001", "Local date-tag version must keep compact display.");
            Require(InstallerDialog.FormatShortVersion("preview-20261228-1817") == "preview-20261228-1817", "Preview tag must not get a v prefix.");
            Require(InstallerDialog.FormatShortVersion("") == "", "Empty version must format empty.");
            Require(InstallerDialog.FormatShortVersion(null) == "", "Null version must format empty.");
            return true;
        });
        Check("tip_scan_hash_and_shell_classification", delegate {
            Require(TipScan.IsShellOrSystemHost("explorer"), "explorer must be classified as shell host.");
            Require(TipScan.IsShellOrSystemHost("SearchHost.exe"), "SearchHost.exe must be classified as shell host.");
            Require(TipScan.IsShellOrSystemHost("TextInputHost"), "TextInputHost must be classified as shell host.");
            Require(!TipScan.IsShellOrSystemHost("chrome"), "chrome must not be classified as shell host.");
            Require(!TipScan.IsShellOrSystemHost("Code"), "Code must not be classified as shell host.");
            return true;
        });
        Check("evict_locked_dll_to_trash_and_sweep", delegate {
            string scratchRoot = Path.Combine(output, "evict-check");
            string versionsDir = Path.Combine(scratchRoot, "versions");
            string oldVerDir = Path.Combine(versionsDir, "OLDGEN001");
            string trashDir = Path.Combine(scratchRoot, Machine.TrashDirName);
            Directory.CreateDirectory(oldVerDir);
            string unlockedBig = Path.Combine(oldVerDir, "system.lexicon");
            File.WriteAllBytes(unlockedBig, new byte[4096]);
            string lockedDll = Path.Combine(oldVerDir, "MaNongImeTip.dll");
            File.Copy(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System), "version.dll"), lockedDll, true);
            List<string> trashed;
            bool evictedCleanly;
            IntPtr loaded = LoadLibraryExW(lockedDll, IntPtr.Zero, 1);
            Require(loaded != IntPtr.Zero, "LoadLibraryExW failed to map test DLL as image section.");
            try {
                evictedCleanly = Machine.EvictDirectoryTree(scratchRoot, oldVerDir, trashDir, out trashed);
                Require(!File.Exists(unlockedBig), "Unlocked lexicon should be deleted immediately.");
                Require(!Directory.Exists(oldVerDir), "Old version directory should disappear immediately once locked file moves to .trash.");
                Require(evictedCleanly, "EvictDirectoryTree should return true when target dir is gone.");
                Require(trashed.Count == 1 && File.Exists(trashed[0]), "Locked file should be moved into .trash.");
                Require(trashed[0].StartsWith(trashDir + "\\", StringComparison.OrdinalIgnoreCase), "Locked file should live under .trash.");
                JObject trashedScan = TipScan.Scan(Path.Combine(scratchRoot, "tips", "NEW", "MaNongImeTip.dll"), new string('0', 64));
                Require(TipScan.StaleUserPids(trashedScan).Contains(Process.GetCurrentProcess().Id) || !File.Exists(lockedDll),
                    "TipScan should track stale user PID when inspecting renamed DLL.");
                Require(TipScan.StaleDllPaths(trashedScan).Count >= 1,
                    "TipScan should include .trash DLL path even after old version directory was evicted.");
            }
            finally {
                FreeLibrary(loaded);
            }
            Machine.SweepTrash(scratchRoot);
            Require(!Directory.Exists(trashDir), "SweepTrash should remove .trash once the lock handle is released.");
            return new JObject { { "trashed_count", trashed.Count }, { "swept_clean", !Directory.Exists(trashDir) } };
        });
        Check("user_preferences_seed_and_merge", delegate {
            string prefPath = Path.Combine(output, "prefs-check", "input-config.json");
            JObject seeded = UserPreferences.Apply(prefPath, new InstallerUserChoice {
                Orientation = 1,
                SizePreset = InstallerSizePreset.Compact
            });
            ExistingUserAppearance first = UserPreferences.Inspect(prefPath);
            Require(first.Exists && first.Orientation == 1 && first.UiScale == 85 && first.HeaderHeight == 30 && first.CandidateSize == 14 && first.RowHeight == 28,
                "Seeded preferences did not match Compact horizontal expectations.");
            JObject mergedKeep = UserPreferences.Apply(prefPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            ExistingUserAppearance second = UserPreferences.Inspect(prefPath);
            Require(second.Exists && second.Orientation == 0 && second.UiScale == 85 && second.HeaderHeight == 30,
                "KeepExisting merge overwrote prior compact metrics.");
            JObject mergedLarge = UserPreferences.Apply(prefPath, new InstallerUserChoice {
                Orientation = 1,
                SizePreset = InstallerSizePreset.Large,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            ExistingUserAppearance third = UserPreferences.Inspect(prefPath);
            Require(third.Exists && third.Orientation == 1 && third.UiScale == 110 && third.HeaderHeight == 52 && third.RowHeight == 44,
                "Large preset merge did not update dimensions.");
            Dictionary<string, object> seededDoc = Json.ReadObject(prefPath);
            Dictionary<string, object> seededApp = Json.Obj(Json.Obj(seededDoc, "preferences"), "appearance");
            Require(Json.Str(seededApp, "font") == UserPreferences.DefaultFontFamily &&
                Json.Long(seededApp, "font_generation") == UserPreferences.CurrentFontGeneration,
                "Seeded preferences did not set LXGW WenKai and font_generation=1.");

            UserPreferences.Apply(prefPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.SourceHanSans
            });
            Require(UserPreferences.Inspect(prefPath).Font == UserPreferences.SourceHanSansFontFamily,
                "Explicit SourceHanSans choice did not persist Source Han Sans SC.");

            UserPreferences.Apply(prefPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.SystemYaHei
            });
            Require(UserPreferences.Inspect(prefPath).Font == UserPreferences.LegacyDefaultFontFamily,
                "Explicit SystemYaHei choice did not persist Microsoft YaHei UI.");

            Require(UserPreferences.TargetFontFamilyFor(new InstallerUserChoice {
                FontChoice = InstallerFontChoice.SourceHanSans,
                ResolvedFontFamily = "Source Han Sans CN"
            }) == "Source Han Sans CN", "TargetFontFamilyFor should honor matched Source Han Sans CN alias.");
            Require(UserPreferences.TargetFontFamilyFor(new InstallerUserChoice {
                FontChoice = InstallerFontChoice.LxgwWenKai
            }) == UserPreferences.DefaultFontFamily, "TargetFontFamilyFor default should be LXGW WenKai.");

            string legacyPath = Path.Combine(output, "prefs-check", "legacy-input-config.json");
            Json.WriteAtomically(legacyPath, new JObject {
                { "schema_version", 1 },
                { "revision", 3 },
                { "chinese_mode", true },
                { "full_width_punctuation", true },
                { "shift_toggle", true },
                { "traditional", false },
                { "preferences", new JObject {
                    { "appearance", new JObject {
                        { "orientation", 0 },
                        { "font", UserPreferences.LegacyDefaultFontFamily }
                    } }
                } }
            });
            JObject legacyMerged = UserPreferences.Apply(legacyPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            Dictionary<string, object> migratedDoc = Json.ReadObject(legacyPath);
            Dictionary<string, object> migratedApp = Json.Obj(Json.Obj(migratedDoc, "preferences"), "appearance");
            Require(Json.Str(migratedApp, "font") == UserPreferences.DefaultFontFamily &&
                Json.Long(migratedApp, "font_generation") == UserPreferences.CurrentFontGeneration,
                "Legacy default font was not migrated once to LXGW WenKai.");

            migratedApp["font"] = UserPreferences.LegacyDefaultFontFamily;
            Json.WriteAtomically(legacyPath, migratedDoc);
            JObject manualKept = UserPreferences.Apply(legacyPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            Dictionary<string, object> keptDoc = Json.ReadObject(legacyPath);
            Dictionary<string, object> keptApp = Json.Obj(Json.Obj(keptDoc, "preferences"), "appearance");
            bool manualChanged = false;
            foreach (KeyValuePair<string, object> field in manualKept.Fields) {
                if (field.Key == "changed" && field.Value is bool) manualChanged = (bool)field.Value;
            }
            Require(!manualChanged &&
                Json.Str(keptApp, "font") == UserPreferences.LegacyDefaultFontFamily,
                "Explicitly chosen Microsoft YaHei UI at font_generation=1 was overwritten.");
            Require(!seededApp.ContainsKey("high_dpi_ui_scale"),
                "Freshly seeded preferences should not emit high_dpi_ui_scale.");

            string sidecarPath = Path.Combine(output, "prefs-check", "sidecar-input-config.json");
            Json.WriteAtomically(sidecarPath, new JObject {
                { "schema_version", 1 },
                { "revision", 10 },
                { "chinese_mode", true },
                { "full_width_punctuation", true },
                { "shift_toggle", true },
                { "traditional", false }
            });
            Json.WriteAtomically(Path.ChangeExtension(sidecarPath, "saved-preferences.json"), new JObject {
                { "schema_version", 1 },
                { "revision", 12 },
                { "chinese_mode", true },
                { "full_width_punctuation", true },
                { "shift_toggle", true },
                { "traditional", false },
                { "preferences", new JObject {
                    { "appearance", new JObject {
                        { "orientation", 0 },
                        { "font", UserPreferences.DefaultFontFamily },
                        { "font_generation", UserPreferences.CurrentFontGeneration }
                    } },
                    { "phrases", new object[] {
                        new JObject { { "code", "cs" }, { "text", "测试" } }
                    } }
                } }
            });
            JObject sidecarMerged = UserPreferences.Apply(sidecarPath, new InstallerUserChoice {
                Orientation = 1,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            bool sidecarChanged = false;
            foreach (KeyValuePair<string, object> field in sidecarMerged.Fields) {
                if (field.Key == "changed" && field.Value is bool) sidecarChanged = (bool)field.Value;
            }
            Dictionary<string, object> sidecarDoc = Json.ReadObject(sidecarPath);
            Dictionary<string, object> sidecarPrefs = Json.Obj(sidecarDoc, "preferences");
            Dictionary<string, object> sidecarApp = Json.Obj(sidecarPrefs, "appearance");
            var sidecarPhrases = Json.Field(sidecarPrefs, "phrases") as System.Collections.ICollection;
            Require(sidecarChanged && sidecarPrefs != null &&
                Json.Long(sidecarApp, "orientation") == 1 &&
                Json.Long(sidecarDoc, "revision") == 13 &&
                sidecarPhrases != null && sidecarPhrases.Count == 1,
                "Saved-preferences sidecar was not attached and updated with new orientation.");

            string diagPath = Path.Combine(output, "prefs-check", "diag-input-config.json");
            Json.WriteAtomically(diagPath, new JObject {
                { "schema_version", 1 },
                { "revision", 4 },
                { "chinese_mode", true },
                { "full_width_punctuation", true },
                { "shift_toggle", true },
                { "traditional", false },
                { "preferences", new JObject {
                    { "appearance", new JObject {
                        { "orientation", 1 },
                        { "diagnostics", true },
                        { "font", UserPreferences.DefaultFontFamily },
                        { "font_generation", UserPreferences.CurrentFontGeneration }
                    } }
                } }
            });
            Require(UserPreferences.Inspect(diagPath).Orientation == 0,
                "Inspect should report effective vertical orientation when diagnostics is enabled.");
            JObject diagKept = UserPreferences.Apply(diagPath, new InstallerUserChoice {
                Orientation = 0,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            bool diagKeptChanged = false;
            foreach (KeyValuePair<string, object> field in diagKept.Fields) {
                if (field.Key == "changed" && field.Value is bool) diagKeptChanged = (bool)field.Value;
            }
            Dictionary<string, object> diagKeptApp = Json.Obj(Json.Obj(Json.ReadObject(diagPath), "preferences"), "appearance");
            Require(!diagKeptChanged &&
                Json.Long(diagKeptApp, "orientation") == 1 &&
                Json.True(diagKeptApp, "diagnostics"),
                "Keeping effective vertical orientation should not rewrite or clear diagnostics.");
            JObject diagHoriz = UserPreferences.Apply(diagPath, new InstallerUserChoice {
                Orientation = 1,
                SizePreset = InstallerSizePreset.KeepExisting,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            bool diagHorizChanged = false;
            foreach (KeyValuePair<string, object> field in diagHoriz.Fields) {
                if (field.Key == "changed" && field.Value is bool) diagHorizChanged = (bool)field.Value;
            }
            Dictionary<string, object> diagHorizDoc = Json.ReadObject(diagPath);
            Dictionary<string, object> diagHorizApp = Json.Obj(Json.Obj(diagHorizDoc, "preferences"), "appearance");
            Require(diagHorizChanged &&
                Json.Long(diagHorizApp, "orientation") == 1 &&
                !Json.True(diagHorizApp, "diagnostics") &&
                UserPreferences.Inspect(diagPath).Orientation == 1,
                "Explicitly choosing horizontal orientation should clear diagnostics so horizontal layout takes effect.");

            diagHorizApp["ui_scale"] = 175;
            diagHorizApp["high_dpi_ui_scale"] = 150;
            Json.WriteAtomically(diagPath, diagHorizDoc);
            Require(UserPreferences.Inspect(diagPath).UiScale == 175,
                "Inspect should preserve ui_scale up to 200.");
            UserPreferences.Apply(diagPath, new InstallerUserChoice {
                Orientation = 1,
                SizePreset = InstallerSizePreset.Standard,
                FontChoice = InstallerFontChoice.KeepExisting
            });
            Dictionary<string, object> scaledApp = Json.Obj(Json.Obj(Json.ReadObject(diagPath), "preferences"), "appearance");
            Require(Json.Long(scaledApp, "ui_scale") == 100 &&
                Json.Long(scaledApp, "high_dpi_ui_scale") == 0,
                "Explicit size preset should reset existing high_dpi_ui_scale to 0.");

            return new JObject {
                { "seeded", seeded },
                { "merged_keep", mergedKeep },
                { "merged_large", mergedLarge },
                { "legacy_migrated", legacyMerged },
                { "manual_kept", manualKept },
                { "sidecar_merged", sidecarMerged },
                { "diag_horizontal", diagHoriz }
            };
        });
        Check("downloadable_fonts_and_license_tombstones", delegate {
            Require(Machine.FindDownloadableFont("lxgw-wenkai") != null, "Missing lxgw-wenkai spec.");
            Require(Machine.FindDownloadableFont("source-han-sans") != null, "Missing source-han-sans spec.");
            foreach (Machine.DownloadableFontSpec spec in Machine.DownloadableFonts) {
                Require(spec.Bytes > 0 && spec.Sha256.Length == 64 && spec.Urls.Length >= 2,
                    "Incomplete downloadable font spec: " + spec.Id);
            }
            Require(Machine.HasValidFontHeader(new byte[] { 0x00, 0x01, 0x00, 0x00 }, false), "TrueType header should pass.");
            Require(Machine.HasValidFontHeader(new byte[] { 0x4F, 0x54, 0x54, 0x4F }, true), "OpenType OTTO header should pass.");
            Require(!Machine.HasValidFontHeader(new byte[] { 0x3C, 0x68, 0x74, 0x6D }, false), "HTML error body must be rejected as TTF.");
            Require(!Machine.HasValidFontHeader(new byte[] { 0x3C, 0x68, 0x74, 0x6D }, true), "HTML error body must be rejected as OTF.");

            string tombRoot = Path.Combine(output, "license-tombstone-check");
            foreach (Machine.DownloadableFontSpec spec in Machine.DownloadableFonts) {
                string lic = Path.Combine(tombRoot, spec.LicenseRelativePath);
                Directory.CreateDirectory(Path.GetDirectoryName(lic));
                File.WriteAllText(lic, "OFL");
            }
            Require(Machine.ContainsOnlyTombstones(tombRoot), "Both font license folders should be accepted as known tombstones.");
            return new JObject { { "font_count", Machine.DownloadableFonts.Length } };
        });
        Check("installer_ui_per_monitor_dpi_and_workarea_fit", delegate {
            const int fixedDialogStyle = unchecked((int)0x80C80000); // WS_POPUP | WS_CAPTION | WS_SYSMENU
            const int fixedDialogExStyle = 0x00010101; // WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CONTROLPARENT

            Rectangle work4k = new Rectangle(0, 0, 3840, 2064);
            foreach (int dpi in new[] { 96, 120, 144, 168, 192, 240 }) {
                float expected = dpi / 96f;
                float actual = InstallerDialog.ComputeEffectiveScaleForMetrics(dpi, work4k, 630, fixedDialogStyle, fixedDialogExStyle);
                Require(Math.Abs(actual - expected) < 0.001f,
                    "4K work area should preserve native DPI scale at " + dpi + " DPI, got " + actual);
            }

            Rectangle work1080p175 = new Rectangle(0, 0, 1920, 996);
            float scale1080p175 = InstallerDialog.ComputeEffectiveScaleForMetrics(168, work1080p175, 630, fixedDialogStyle, fixedDialogExStyle);
            Size outer1080p175 = Native.OuterSizeForClientAndDpi(
                (int)Math.Round(640 * scale1080p175),
                (int)Math.Round(630 * scale1080p175),
                fixedDialogStyle,
                fixedDialogExStyle,
                168
            );
            Require(scale1080p175 < 1.75f && scale1080p175 > 1.25f && outer1080p175.Height <= work1080p175.Height,
                "1080p @ 175% must clamp effective UI scale so outer window height fits work area (" + outer1080p175.Height + " vs " + work1080p175.Height + ").");

            Rectangle work1080p200 = new Rectangle(0, 0, 1920, 984);
            float scale1080p200 = InstallerDialog.ComputeEffectiveScaleForMetrics(192, work1080p200, 630, fixedDialogStyle, fixedDialogExStyle);
            Size outer1080p200 = Native.OuterSizeForClientAndDpi(
                (int)Math.Round(640 * scale1080p200),
                (int)Math.Round(630 * scale1080p200),
                fixedDialogStyle,
                fixedDialogExStyle,
                192
            );
            Require(scale1080p200 < 2.0f && outer1080p200.Height <= work1080p200.Height,
                "1080p @ 200% must clamp effective UI scale so outer window height fits work area (" + outer1080p200.Height + " vs " + work1080p200.Height + ").");

            IntPtr prevCtx = IntPtr.Zero;
            try { prevCtx = SetThreadDpiAwarenessContext((IntPtr)(-4)); }
            catch (Exception) { }
            try {
                var opts = new InstallerDialogOptions {
                    Mode = InstallerMode.Upgrade,
                    ProductName = "当码农想要个输入法",
                    Version = "2026.12.12-test0001",
                    InstalledVersionHint = "960B5BD9FEB0",
                    AllowPreferenceSelection = true,
                    ExistingAppearance = new ExistingUserAppearance {
                        Exists = true,
                        Orientation = 1,
                        UiScale = 100,
                        Font = UserPreferences.DefaultFontFamily,
                        FontGeneration = UserPreferences.CurrentFontGeneration
                    }
                };
                using (var dialog = new InstallerDialog(opts)) {
                    IntPtr hwnd = dialog.Handle;
                    Require(hwnd != IntPtr.Zero, "Failed to create offscreen InstallerDialog HWND.");

                    var scalesObserved = new List<double>();
                    foreach (int dpi in new[] { 96, 120, 144, 168, 192, 96 }) {
                        var suggested = new Native.NativeRect {
                            Left = 60,
                            Top = 40,
                            Right = 60 + (int)Math.Round(656.0 * dpi / 96.0),
                            Bottom = 40 + (int)Math.Round(675.0 * dpi / 96.0)
                        };
                        IntPtr rectMem = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(Native.NativeRect)));
                        try {
                            Marshal.StructureToPtr(suggested, rectMem, false);
                            IntPtr wParam = (IntPtr)((dpi << 16) | (dpi & 0xFFFF));
                            SendMessageW(hwnd, 0x02E0, wParam, rectMem);
                        }
                        finally {
                            Marshal.FreeHGlobal(rectMem);
                        }

                        Require(dialog.WindowDpi == dpi, "WindowDpi did not update on WM_DPICHANGED to " + dpi);
                        int margin = dialog.ScaledForTest(40);
                        int expectedW = dialog.ScaledForTest(640);
                        int expectedH = dialog.ScaledForTest(630);
                        Require(dialog.ClientSize.Width == expectedW && dialog.ClientSize.Height == expectedH,
                            "ClientSize mismatch at " + dpi + " DPI: got " + dialog.ClientSize + ", expected " + expectedW + "x" + expectedH);

                        int expectedRight = dialog.ClientSize.Width - margin;
                        Require(dialog.OrientBarBoundsForTest.Right == expectedRight &&
                            dialog.SizeBarBoundsForTest.Right == expectedRight &&
                            dialog.FontBarBoundsForTest.Right == expectedRight &&
                            dialog.ActionButtonBoundsForTest.Right == expectedRight,
                            "Controls drifted from right content edge at " + dpi + " DPI: barRight=" +
                            dialog.OrientBarBoundsForTest.Right + ", btnRight=" + dialog.ActionButtonBoundsForTest.Right +
                            ", expected=" + expectedRight);

                        int footerTop = dialog.ClientSize.Height - dialog.ScaledForTest(78);
                        Require(dialog.ActionButtonBoundsForTest.Top == footerTop + dialog.ScaledForTest(19) &&
                            dialog.ActionButtonBoundsForTest.Bottom < dialog.ClientSize.Height,
                            "Footer buttons drifted from footer band at " + dpi + " DPI.");

                        scalesObserved.Add(Math.Round(dialog.UiScale, 3));

                        if (dpi == 168) {
                            using (var bmp = new Bitmap(dialog.ClientSize.Width, dialog.ClientSize.Height)) {
                                dialog.DrawToBitmap(bmp, new Rectangle(0, 0, bmp.Width, bmp.Height));
                            }
                            dialog.ApplySnapshotStateForTest(InstallerStage.Succeeded, 3, 100, null, null, "测试提示行", null, null, 1, InstallerSizePreset.KeepExisting);
                            Require(dialog.ClientSize.Height == dialog.ScaledForTest(498) &&
                                dialog.CloseButtonBoundsForTest.Right == dialog.ClientSize.Width - margin,
                                "Succeeded stage layout drifted at 168 DPI.");
                            dialog.ApplySnapshotStateForTest(InstallerStage.Ready, -1, 0, null, null, null, null, null, 1, InstallerSizePreset.KeepExisting);
                        }
                    }

                    return new JObject {
                        { "scale_1080p_175", Math.Round(scale1080p175, 4) },
                        { "scale_1080p_200", Math.Round(scale1080p200, 4) },
                        { "wm_dpichanged_scales", scalesObserved }
                    };
                }
            }
            finally {
                if (prevCtx != IntPtr.Zero) {
                    try { SetThreadDpiAwarenessContext(prevCtx); }
                    catch (Exception) { }
                }
            }
        });
        Check("msvc_quote_and_pending_rename_scrub", delegate {
            Require(Native.Quote("") == "\"\"", "Empty argument must quote to empty pair.");
            Require(Native.Quote(@"C:\Program Files\MaNongIme\") == "\"C:\\Program Files\\MaNongIme\\\\\"",
                "Trailing backslash inside spaces must double before closing quote.");
            Require(Native.Quote("a\\\"b c") == "\"a\\\\\\\"b c\"",
                "Backslashes before embedded quote must double cleanly.");
            string installRoot = @"C:\Program Files\MaNongIme";
            string[] sampleOps = new[] {
                @"\??\C:\Program Files\MaNongIme\versions\old\foo.dll", "",
                @"\??\C:\Program Files\MaNongIme\.trash\tip.dll", "",
                @"\??\C:\Windows\Temp\other.tmp", @"\??\C:\Windows\Temp\other2.tmp"
            };
            string[] scrubbed = Machine.FilterPendingRenameOperations(sampleOps, installRoot);
            Require(scrubbed.Length == 4 &&
                scrubbed[0] == @"\??\C:\Program Files\MaNongIme\.trash\tip.dll" &&
                scrubbed[2] == @"\??\C:\Windows\Temp\other.tmp",
                "Scrubber must remove non-trash InstallRoot entries while keeping .trash and unrelated entries.");
            return true;
        });
        Check("installer_enforces_tls13_only", delegate {
            return VerifyInstallerEnforcesTls13Only(output);
        });
    }

    static JObject VerifyInstallerEnforcesTls13Only(string output)
    {
        SecurityProtocolType originalProtocol = ServicePointManager.SecurityProtocol;
        try {
            // 1. Pre-pollute with TLS 1.0 | TLS 1.1 | TLS 1.2 and assert ConfigureTls13Only overwrites strictly to TLS 1.3 (12288).
            ServicePointManager.SecurityProtocol = (SecurityProtocolType)(192 | 768 | 3072);
            UserPreferences.ConfigureTls13Only();
            int configuredBits = (int)ServicePointManager.SecurityProtocol;
            Require(ServicePointManager.SecurityProtocol == UserPreferences.Tls13SecurityProtocol && configuredBits == 12288,
                "ConfigureTls13Only must set SecurityProtocol strictly to 12288 (TLS 1.3), got " + configuredBits);
            Require((configuredBits & (48 | 192 | 768 | 3072)) == 0,
                "ConfigureTls13Only must clear SSL 3.0 / TLS 1.0 / 1.1 / 1.2 bits, got " + configuredBits);

            // 2. Local TLS 1.2-only mock TcpListener: verify DownloadFontWithFallback enforces TLS 1.3 and hard-fails on TLS 1.2.
            byte[] capturedClientHello = null;
            int capturedLength = 0;
            bool acceptedConnection = false;
            var listener = new TcpListener(IPAddress.Loopback, 0);
            listener.Start();
            int port = ((IPEndPoint)listener.LocalEndpoint).Port;
            var serverThread = new Thread(delegate() {
                try {
                    using (TcpClient client = listener.AcceptTcpClient()) {
                        acceptedConnection = true;
                        client.ReceiveTimeout = 5000;
                        client.SendTimeout = 5000;
                        using (NetworkStream stream = client.GetStream()) {
                            byte[] record = ReadSingleTlsRecord(stream, 16384 + 5);
                            if (record != null && record.Length > 0) {
                                capturedClientHello = record;
                                capturedLength = record.Length;
                            }
                            byte[] tls12ServerHello = BuildMinimalTls12ServerHello();
                            stream.Write(tls12ServerHello, 0, tls12ServerHello.Length);
                            stream.Flush();
                            try { client.Client.Shutdown(SocketShutdown.Send); }
                            catch (Exception) { }
                            // Briefly drain peer alert/EOF so client reads ServerHello cleanly before socket close.
                            try {
                                client.ReceiveTimeout = 500;
                                byte[] drain = new byte[64];
                                stream.Read(drain, 0, drain.Length);
                            }
                            catch (Exception) { }
                        }
                    }
                }
                catch (SocketException) { }
                catch (ObjectDisposedException) { }
                catch (IOException) { }
            });
            serverThread.IsBackground = true;
            serverThread.Start();

            bool threwIoException = false;
            string ioErrorMessage = null;
            try {
                // Re-pollute before DownloadFontWithFallback to verify DownloadFontWithFallback itself calls ConfigureTls13Only().
                ServicePointManager.SecurityProtocol = (SecurityProtocolType)(192 | 768 | 3072);
                var mockSpec = new Machine.DownloadableFontSpec(
                    "tls13-mock-font",
                    "TLS13测试字体",
                    "TLS13 Mock Font",
                    new string[0],
                    "tls13-mock.ttf",
                    "TLS13 Mock Font (TrueType)",
                    1024L,
                    new string('0', 64),
                    false,
                    new string[] { "https://127.0.0.1:" + port.ToString(System.Globalization.CultureInfo.InvariantCulture) + "/font.ttf" },
                    "fonts/mock-OFL.txt",
                    "mock",
                    @"licenses\mock\OFL.txt",
                    10L,
                    new string('0', 64)
                );
                string destPath = Path.Combine(output, "tls13-check", "tls13-mock.ttf");
                try {
                    UserPreferences.DownloadFontWithFallback(mockSpec, destPath, null);
                }
                catch (IOException error) {
                    threwIoException = true;
                    ioErrorMessage = error.Message;
                }
            }
            finally {
                try { listener.Stop(); }
                catch (Exception) { }
                serverThread.Join(3000);
            }

            Require(threwIoException, "DownloadFontWithFallback must hard-fail with IOException against a TLS 1.2-only server.");
            Require(ServicePointManager.SecurityProtocol == UserPreferences.Tls13SecurityProtocol,
                "DownloadFontWithFallback must leave SecurityProtocol set strictly to TLS 1.3 (12288).");

            var parsedVersions = new List<string>();
            if (capturedClientHello != null && capturedLength > 0) {
                List<int> versions = ParseClientHelloSupportedVersions(capturedClientHello, capturedLength);
                Require(versions != null && versions.Count > 0,
                    "Captured ClientHello did not include a valid supported_versions (0x002b) extension.");
                bool hasTls13 = false;
                foreach (int v in versions) {
                    parsedVersions.Add("0x" + v.ToString("x4", System.Globalization.CultureInfo.InvariantCulture));
                    if (IsTlsGreaseValue(v)) continue;
                    Require(v != 0x0303, "ClientHello supported_versions must not offer TLS 1.2 (0x0303).");
                    Require(v == 0x0304, "ClientHello supported_versions must only offer TLS 1.3 (0x0304), got 0x" +
                        v.ToString("x4", System.Globalization.CultureInfo.InvariantCulture));
                    hasTls13 = true;
                }
                Require(hasTls13, "ClientHello supported_versions must offer TLS 1.3 (0x0304).");
            }

            return new JObject {
                { "security_protocol_bits", (int)ServicePointManager.SecurityProtocol },
                { "accepted_connection", acceptedConnection },
                { "client_hello_bytes", capturedLength },
                { "supported_versions", parsedVersions },
                { "threw_io_exception", threwIoException },
                { "error_preview", ioErrorMessage == null ? "" : ioErrorMessage }
            };
        }
        finally {
            ServicePointManager.SecurityProtocol = originalProtocol;
        }
    }

    static byte[] ReadSingleTlsRecord(NetworkStream stream, int maxBytes)
    {
        byte[] header = new byte[5];
        int headerRead = ReadExactUpTo(stream, header, 0, 5);
        if (headerRead < 5) return null;
        int payloadLen = (header[3] << 8) | header[4];
        int totalLen = 5 + payloadLen;
        if (payloadLen <= 0 || totalLen > maxBytes) return null;
        byte[] record = new byte[totalLen];
        Buffer.BlockCopy(header, 0, record, 0, 5);
        int bodyRead = ReadExactUpTo(stream, record, 5, payloadLen);
        if (bodyRead < payloadLen) return null;
        return record;
    }

    static int ReadExactUpTo(NetworkStream stream, byte[] buffer, int offset, int count)
    {
        int total = 0;
        while (total < count) {
            int n = stream.Read(buffer, offset + total, count - total);
            if (n <= 0) break;
            total += n;
        }
        return total;
    }

    static byte[] BuildMinimalTls12ServerHello()
    {
        // TLS 1.2 Handshake Record (0x16, 0x03 0x03, len=42):
        // ServerHello (0x02, len=38): legacy_version=0x0303, 32B random, session_id_len=0,
        // cipher_suite=0xC02F (TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256), compression=0x00, no extensions.
        byte[] msg = new byte[47];
        msg[0] = 0x16;
        msg[1] = 0x03;
        msg[2] = 0x03;
        msg[3] = 0x00;
        msg[4] = 0x2A;
        msg[5] = 0x02;
        msg[6] = 0x00;
        msg[7] = 0x00;
        msg[8] = 0x26;
        msg[9] = 0x03;
        msg[10] = 0x03;
        for (int i = 0; i < 32; i++) msg[11 + i] = 0x11;
        msg[43] = 0x00;
        msg[44] = 0xC0;
        msg[45] = 0x2F;
        msg[46] = 0x00;
        return msg;
    }

    static bool IsTlsGreaseValue(int value)
    {
        int hi = (value >> 8) & 0xFF;
        int lo = value & 0xFF;
        return hi == lo && (lo & 0x0F) == 0x0A;
    }

    static List<int> ParseClientHelloSupportedVersions(byte[] record, int length)
    {
        if (record == null || length < 9) return null;
        if (record[0] != 0x16) return null; // Handshake record
        int recLen = (record[3] << 8) | record[4];
        if (5 + recLen > length) return null;
        if (record[5] != 0x01) return null; // ClientHello
        int hsLen = (record[6] << 16) | (record[7] << 8) | record[8];
        int hsEnd = 9 + hsLen;
        if (hsEnd > 5 + recLen) return null;

        int pos = 9;
        if (pos + 34 > hsEnd) return null;
        pos += 34; // legacy_version (2) + random (32)

        if (pos + 1 > hsEnd) return null;
        int sessionIdLen = record[pos++];
        if (pos + sessionIdLen > hsEnd) return null;
        pos += sessionIdLen;

        if (pos + 2 > hsEnd) return null;
        int cipherSuitesLen = (record[pos] << 8) | record[pos + 1];
        pos += 2;
        if (pos + cipherSuitesLen > hsEnd) return null;
        pos += cipherSuitesLen;

        if (pos + 1 > hsEnd) return null;
        int compMethodsLen = record[pos++];
        if (pos + compMethodsLen > hsEnd) return null;
        pos += compMethodsLen;

        if (pos + 2 > hsEnd) return null;
        int extsLen = (record[pos] << 8) | record[pos + 1];
        pos += 2;
        int extsEnd = pos + extsLen;
        if (extsEnd > hsEnd) return null;

        while (pos + 4 <= extsEnd) {
            int extType = (record[pos] << 8) | record[pos + 1];
            int extLen = (record[pos + 2] << 8) | record[pos + 3];
            pos += 4;
            if (pos + extLen > extsEnd) return null;
            if (extType == 0x002b) {
                if (extLen < 3) return null;
                int listLen = record[pos];
                if (listLen < 2 || (listLen % 2) != 0 || 1 + listLen != extLen) return null;
                var versions = new List<int>();
                for (int i = 0; i < listLen; i += 2) {
                    versions.Add((record[pos + 1 + i] << 8) | record[pos + 2 + i]);
                }
                return versions;
            }
            pos += extLen;
        }
        return null;
    }

    [DllImport("user32.dll")]
    static extern IntPtr SetThreadDpiAwarenessContext(IntPtr dpiContext);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr LoadLibraryExW(string lpLibFileName, IntPtr hFile, uint dwFlags);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool FreeLibrary(IntPtr hLibModule);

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
                Require(WaitFor(delegate { return Hosts.OwnedCount(hostPath) == 0 && !Startup.TaskRunning(task); }, 15000), "The host or the launcher did not exit.");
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
            List<Process> leftovers = Hosts.Owned(hostPath);
            try {
                foreach (Process leftover in leftovers) {
                    try { leftover.Kill(); }
                    catch (Exception) { }
                }
            }
            finally { Hosts.DisposeAll(leftovers); }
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
