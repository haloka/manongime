using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Principal;
using Microsoft.Win32;

// The elevated install half: Program Files and machine-wide TSF registration.
// Shared identity/uninstall helpers live in MachineUninstall.cs.
internal static partial class Machine
{
    internal static int Install(Payload payload, string fontId, string stagedFontSource)
    {
        RequireAdministrator();
        string root = SafeRoot(InstallRoot);
        string markerPath = Path.Combine(root, MarkerName);
        string statePath = Path.Combine(root, StateName);
        string versions = Path.Combine(root, "versions");
        Dictionary<string, object> marker = Json.ReadObject(markerPath);
        if (marker != null && Json.Str(marker, "product_id") != ProductId) throw new InvalidOperationException("InstallRoot belongs to a different product: " + root);
        var set = new InstallSet(payload.ReadAll(Setup.SetPrefix + InstallSet.ManifestName), Setup.InstallSetManifestSha256, Setup.PayloadId);
        string payloadId = set.PayloadId;
        string canonical = Native.ChildPath(versions, Path.Combine(versions, payloadId));
        string versionDirectory = canonical;
        Dictionary<string, object> previous = Json.ReadObject(statePath);
        bool forwardOnly = previous != null && Json.Str(previous, "retention_policy") == "latest-only";
        bool newInstall = marker == null;
        bool preexisting = false;
        JObject recovery = null;
        Directory.CreateDirectory(versions);

        if (Directory.Exists(canonical)) {
            string validationError = null;
            try { set.Verify(canonical); }
            catch (Exception error) { validationError = error.Message; }
            if (validationError == null) preexisting = true;
            else {
                string name = payloadId + "-repair-" + DateTime.UtcNow.ToString("yyyyMMddHHmmss", CultureInfo.InvariantCulture) + "-" + Guid.NewGuid().ToString("N").Substring(0, 8);
                versionDirectory = Native.ChildPath(versions, Path.Combine(versions, name));
                recovery = new JObject { { "canonical_path", canonical }, { "reason", "incomplete" }, { "recovery_path", versionDirectory }, { "validation_error", validationError } };
                Log.Write("The installed copy of this generation is damaged ({0}); repairing into {1}", validationError, versionDirectory);
            }
        }
        if (!preexisting) {
            string staging = Native.ChildPath(versions, Path.Combine(versions, ".staging-" + Guid.NewGuid().ToString("N")));
            try {
                Log.Write("Writing the install set to {0}", staging);
                set.Extract(payload, Setup.SetPrefix, staging);
                Tsf.Require(Native.Run(Path.Combine(staging, "cnime-tipctl.exe"), new[] { "self-check", "--dll", Path.Combine(staging, "ime_tip_windows.dll") }, 120000), "Staged DLL self-check failed");
                Directory.Move(staging, versionDirectory);
                staging = null;
            }
            finally {
                if (staging != null && Directory.Exists(staging)) Directory.Delete(Native.ChildPath(versions, staging), true);
            }
        }

        string installedTipSource = Path.Combine(versionDirectory, set.TipName);
        string installedTool = Path.Combine(versionDirectory, set.ToolName);
        string installedLexicon = Path.Combine(versionDirectory, "system.lexicon");
        string installedLexiconManifest = Path.Combine(versionDirectory, "lexicon-source-manifest.json");
        string installedModelHost = Path.Combine(versionDirectory, "model-runtime", set.HostName);
        string engineCurrentPath = Path.Combine(root, EngineCurrentName);
        string tipsRoot = Path.Combine(root, TipsDirName);
        string trashRoot = Path.Combine(root, TrashDirName);
        Directory.CreateDirectory(tipsRoot);
        SweepTrash(root);

        FileIdentity tipIdentity = set.Entry(set.TipName);
        string tipSha256 = tipIdentity.Sha256.ToUpperInvariant();
        bool tipPreexisting;
        string tipDirectory = EnsureTipDeployed(root, tipsRoot, trashRoot, tipSha256, set.TipName, installedTipSource, tipIdentity, installedTool, out tipPreexisting);
        string installedDll = Path.Combine(tipDirectory, set.TipName);

        Tsf.Require(Native.Run(installedTool, new[] { "self-check", "--dll", installedDll }, 120000), "Installed DLL self-check failed before registration");
        if (newInstall) Json.WriteAtomically(markerPath, new JObject { { "product_id", ProductId }, { "tip_clsid", TipClsid }, { "created_utc", Now() } });

        Dictionary<string, object> before = Tsf.Status(installedTool);
        string previousRegisteredDll = Json.True(before, "com") ? Json.Str(before, "path") : null;
        try {
            Tsf.Require(Native.Run(installedTool, new[] { "register", "--dll", installedDll }, 120000), "Registration failed");
            Dictionary<string, object> after = Tsf.Status(installedTool);
            if (!Json.True(after, "complete") || !Native.SamePath(Json.Str(after, "path"), installedDll))
                throw new InvalidOperationException("Post-registration verification did not point to the new installed DLL");
        }
        catch (Exception error) {
            Log.Write("Registration failed: {0}", error.Message);
            if (!forwardOnly && previousRegisteredDll != null && File.Exists(previousRegisteredDll)) {
                Log.Write("Rolling back the registration to {0}", previousRegisteredDll);
                if (Native.Run(installedTool, new[] { "register", "--dll", previousRegisteredDll }, 120000).ExitCode != 0)
                    Log.Write("Registration rollback also failed; the new payload is retained.");
            }
            Dictionary<string, object> rollbackStatus = null;
            try { rollbackStatus = Tsf.Status(installedTool); }
            catch (Exception statusError) { Log.Write("Could not verify the rollback state: {0}", statusError.Message); }
            // Unknown or partial TSF state keeps the payload and management tool for a safe repair.
            if (!forwardOnly && rollbackStatus != null && !Tsf.HasRegistration(rollbackStatus)) {
                if (!preexisting && Directory.Exists(versionDirectory)) {
                    List<string> trashed;
                    if (!EvictDirectoryTree(root, versionDirectory, trashRoot, out trashed))
                        Log.Write("Rollback payload cleanup is pending: {0}", versionDirectory);
                }
                if (!tipPreexisting && Directory.Exists(tipDirectory)) {
                    List<string> tipTrashed;
                    if (!EvictDirectoryTree(root, tipDirectory, trashRoot, out tipTrashed))
                        Log.Write("Rollback TIP cleanup is pending: {0}", tipDirectory);
                }
                if (newInstall && File.Exists(markerPath)) File.Delete(Native.ChildPath(root, markerPath));
                if (Directory.Exists(versions) && IsEmpty(versions)) Directory.Delete(Native.ChildPath(root, versions));
                if (Directory.Exists(tipsRoot) && IsEmpty(tipsRoot)) Directory.Delete(Native.ChildPath(root, tipsRoot));
                SweepTrash(root);
                if (Directory.Exists(root) && IsEmpty(root)) Directory.Delete(root);
            }
            throw;
        }

        bool idempotent = previous != null && Json.Str(previous, "current_payload_id") == payloadId;
        string prefix = idempotent ? "previous_" : "current_";
        string previousGeneration = null;
        if (previous != null) {
            previousGeneration = Json.Str(previous, idempotent ? "previous_engine_generation_id" : "current_engine_generation_id") ?? "";
            if (previousGeneration.Trim().Length == 0)
                previousGeneration = Json.Str(previous, idempotent ? "previous_install_set_payload_id" : "current_install_set_payload_id") ?? "";
        }
        string previousVersionDir = PreviousDirectory(previous, prefix, "version_directory", "tool");
        string previousTipDir = PreviousDirectory(previous, prefix, "tip_directory", "dll");
        if (previous == null && !String.IsNullOrEmpty(previousRegisteredDll)) previousTipDir = Path.GetDirectoryName(previousRegisteredDll);
        int lexiconFormat = (int)Json.Long(Json.ReadObject(installedLexiconManifest), "format_version");
        var state = new JObject {
            { "retention_policy", forwardOnly ? "latest-only" : "current-and-previous" },
            { "product_id", ProductId },
            { "mode", "Install" },
            { "installed_utc", Now() },
            { "current_payload_id", payloadId },
            { "current_sha256", tipSha256 },
            { "current_tool_sha256", set.Entry(set.ToolName).Sha256 },
            { "current_lexicon_sha256", set.Entry("system.lexicon").Sha256 },
            { "current_lexicon_format_version", lexiconFormat },
            { "current_lexicon_manifest_sha256", set.Entry("lexicon-source-manifest.json").Sha256 },
            { "current_dll", installedDll },
            { "current_version_directory", versionDirectory },
            { "current_tip_directory", tipDirectory },
            { "current_tool", installedTool },
            { "current_lexicon", installedLexicon },
            { "current_lexicon_manifest", installedLexiconManifest },
            { "current_install_set_payload_id", payloadId },
            { "current_model_payload_id", set.ModelPayloadId },
            { "current_model_host", installedModelHost },
            { "current_engine_manifest", engineCurrentPath },
            { "current_engine_generation_id", payloadId },
            { "previous_payload_id", Previous(previous, prefix, "payload_id") },
            { "previous_sha256", Previous(previous, prefix, "sha256") },
            { "previous_tool_sha256", Previous(previous, prefix, "tool_sha256") },
            { "previous_lexicon_sha256", Previous(previous, prefix, "lexicon_sha256") },
            { "previous_lexicon_format_version", Previous(previous, prefix, "lexicon_format_version") },
            { "previous_lexicon_manifest_sha256", Previous(previous, prefix, "lexicon_manifest_sha256") },
            { "previous_dll", previous != null ? Previous(previous, prefix, "dll") : previousRegisteredDll },
            { "previous_version_directory", previousVersionDir },
            { "previous_tip_directory", previousTipDir },
            { "previous_tool", Previous(previous, prefix, "tool") },
            { "previous_lexicon", Previous(previous, prefix, "lexicon") },
            { "previous_lexicon_manifest", Previous(previous, prefix, "lexicon_manifest") },
            { "previous_install_set_payload_id", Previous(previous, prefix, "install_set_payload_id") },
            { "previous_model_payload_id", Previous(previous, prefix, "model_payload_id") },
            { "previous_model_host", Previous(previous, prefix, "model_host") },
            { "previous_engine_generation_id", previousGeneration },
            { "payload_recovery", recovery },
            { "signature", "not_verified" }
        };
        string stateRollbackPath = Path.Combine(root, StateRollbackName);
        string engineRollbackPath = Path.Combine(root, EngineRollbackName);
        if (!idempotent && File.Exists(statePath)) File.Copy(statePath, stateRollbackPath, true);
        else if (File.Exists(stateRollbackPath)) File.Delete(Native.ChildPath(root, stateRollbackPath));
        if (!idempotent && File.Exists(engineCurrentPath)) File.Copy(engineCurrentPath, engineRollbackPath, true);
        else if (File.Exists(engineRollbackPath)) File.Delete(Native.ChildPath(root, engineRollbackPath));
        Json.WriteAtomically(statePath, state);
        WriteEngineCurrent(root, versionDirectory, set, previousGeneration);
        InstallSystemFont(payload, root, fontId, stagedFontSource);
        string pendingFile = Path.Combine(root, "uninstall-pending.json");
        if (File.Exists(pendingFile)) File.Delete(Native.ChildPath(root, pendingFile));
        Log.Write("Registered {0}; engine generation {1}", installedDll, payloadId);
        RemoveOldVersions(root, versions, trashRoot, versionDirectory, previousVersionDir, previousGeneration, previous);
        RemoveOldTips(root, tipsRoot, trashRoot, tipDirectory, previousTipDir, previousRegisteredDll);
        SweepTrash(root);
        ScrubPendingRenameOperationsForRoot(root);
        return 0;
    }

    static void InstallSystemFont(Payload payload, string root, string fontId, string stagedFontSource)
    {
        if (String.IsNullOrEmpty(fontId) || String.IsNullOrEmpty(stagedFontSource)) {
            Log.Write("No downloaded font requested for elevated system installation.");
            return;
        }
        DownloadableFontSpec spec = FindDownloadableFont(fontId);
        if (spec == null) throw new ArgumentException("Unknown downloadable font id: " + fontId);

        byte[] license = payload.ReadAll(spec.LicensePayloadPath);
        if (license.LongLength != spec.LicenseBytes ||
            !String.Equals(Native.Sha256(license), spec.LicenseSha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Bundled font license failed integrity verification for " + spec.Id + ".");

        if (!File.Exists(stagedFontSource))
            throw new FileNotFoundException("Staged downloaded font file not found.", stagedFontSource);

        string fontsDir = Native.FullPath(SystemFontsDirectory);
        Directory.CreateDirectory(fontsDir);
        string targetFont = SystemFontPathFor(spec);
        if (File.Exists(targetFont)) {
            Log.Write("System font already present; keeping existing file: {0}", targetFont);
        }
        else {
            // Copy into %WINDIR%\Fonts first so the file inherits ALL APPLICATION PACKAGES read ACLs
            // and is re-verified inside admin-controlled storage before moving into place (TOCTOU defense).
            string tempFont = Path.Combine(fontsDir, ".manongime-font-" + Guid.NewGuid().ToString("N") + ".tmp");
            try {
                File.Copy(stagedFontSource, tempFont, true);
                VerifyDownloadedFontFile(spec, tempFont);
                try {
                    File.Move(tempFont, targetFont);
                    tempFont = null;
                    Log.Write("Installed system font ({0}): {1}", spec.Id, targetFont);
                }
                catch (IOException) {
                    if (!File.Exists(targetFont)) throw;
                    Log.Write("System font appeared concurrently; keeping existing file: {0}", targetFont);
                }
            }
            finally {
                if (tempFont != null && File.Exists(tempFont)) {
                    try { File.Delete(tempFont); }
                    catch (IOException) { }
                    catch (UnauthorizedAccessException) { }
                }
            }
        }

        string licenseTarget = Native.ChildPath(root, Path.Combine(root, spec.LicenseRelativePath));
        string licenseDir = Path.GetDirectoryName(licenseTarget);
        if (!String.IsNullOrEmpty(licenseDir)) Directory.CreateDirectory(licenseDir);
        File.WriteAllBytes(licenseTarget, license);

        using (RegistryKey hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
        using (RegistryKey fontsKey = hklm.CreateSubKey(@"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts")) {
            object existing = fontsKey.GetValue(spec.RegistryName);
            if (existing == null || String.IsNullOrEmpty(Convert.ToString(existing, CultureInfo.InvariantCulture))) {
                fontsKey.SetValue(spec.RegistryName, spec.FileName, RegistryValueKind.String);
                Log.Write("Registered system font {0} -> {1}", spec.RegistryName, spec.FileName);
            }
        }
        Native.ActivateSystemFont(targetFont);
    }

    internal static int RollbackRegistration(string previousDll)
    {
        RequireAdministrator();
        string root = SafeRoot(InstallRoot);
        if (String.IsNullOrEmpty(previousDll) || !File.Exists(previousDll)) {
            Log.Write("Rollback target DLL missing: {0}", previousDll);
            return 1;
        }
        string validatedDll = Native.ChildPath(root, previousDll);
        string statePath = Path.Combine(root, StateName);
        Dictionary<string, object> state = Json.ReadObject(statePath);
        string failedDll = Json.Str(state, "current_dll");
        string failedVersionDir = Json.Str(state, "current_version_directory") ?? (String.IsNullOrEmpty(Json.Str(state, "current_tool")) ? null : Path.GetDirectoryName(Json.Str(state, "current_tool")));
        string failedTipDir = Json.Str(state, "current_tip_directory") ?? (String.IsNullOrEmpty(failedDll) ? null : Path.GetDirectoryName(failedDll));
        string restoredVersionDir = Json.Str(state, "previous_version_directory") ?? (String.IsNullOrEmpty(Json.Str(state, "previous_tool")) ? null : Path.GetDirectoryName(Json.Str(state, "previous_tool")));
        string tool = FindTool(root, state);
        if (tool == null) {
            Log.Write("Rollback registration tool not found.");
            return 1;
        }
        Tsf.Require(Native.Run(tool, new[] { "register", "--dll", validatedDll }, 120000), "Rollback registration failed");
        Dictionary<string, object> after = Tsf.Status(tool);
        if (!Json.True(after, "complete") || !Native.SamePath(Json.Str(after, "path"), validatedDll)) {
            throw new InvalidOperationException("Rollback registration verification did not point back to the previous DLL");
        }
        string stateRollbackPath = Path.Combine(root, StateRollbackName);
        if (File.Exists(stateRollbackPath)) {
            File.Copy(stateRollbackPath, statePath, true);
            File.Delete(Native.ChildPath(root, stateRollbackPath));
        }
        string engineCurrentPath = Path.Combine(root, EngineCurrentName);
        string engineRollbackPath = Path.Combine(root, EngineRollbackName);
        if (File.Exists(engineRollbackPath)) {
            File.Copy(engineRollbackPath, engineCurrentPath, true);
            File.Delete(Native.ChildPath(root, engineRollbackPath));
        }
        string trashRoot = Path.Combine(root, TrashDirName);
        if (!String.IsNullOrEmpty(failedVersionDir) && !Native.SamePath(failedVersionDir, restoredVersionDir) && Directory.Exists(failedVersionDir)) {
            try {
                List<string> trashed;
                EvictDirectoryTree(root, failedVersionDir, trashRoot, out trashed);
                foreach (string item in trashed) Log.Write("Rollback failed-version locked file moved to trash: {0}", item);
            }
            catch (Exception error) { Log.Write("Rollback failed-version cleanup failed: {0}", error.Message); }
        }
        string tipsPrefix = Native.FullPath(Path.Combine(root, TipsDirName)) + "\\";
        if (!String.IsNullOrEmpty(failedTipDir) &&
            !Native.SamePath(failedTipDir, Path.GetDirectoryName(validatedDll)) &&
            Native.FullPath(failedTipDir).StartsWith(tipsPrefix, StringComparison.OrdinalIgnoreCase) &&
            Directory.Exists(failedTipDir)) {
            try {
                List<string> tipTrashed;
                EvictDirectoryTree(root, failedTipDir, trashRoot, out tipTrashed);
                foreach (string item in tipTrashed) Log.Write("Rollback failed-tip locked file moved to trash: {0}", item);
            }
            catch (Exception error) { Log.Write("Rollback failed-tip cleanup failed: {0}", error.Message); }
        }
        SweepTrash(root);
        Log.Write("Rolled back TSF registration and manifests to {0}", validatedDll);
        return 0;
    }

    static string EnsureTipDeployed(
        string root,
        string tipsRoot,
        string trashRoot,
        string tipSha256,
        string tipName,
        string sourceDll,
        FileIdentity tipIdentity,
        string tool,
        out bool preexisting)
    {
        string canonicalTipDir = Native.ChildPath(tipsRoot, Path.Combine(tipsRoot, tipSha256));
        string tipDir = canonicalTipDir;
        preexisting = false;
        if (Directory.Exists(canonicalTipDir)) {
            if (IsValidTipDirectory(canonicalTipDir, tipName, tipIdentity)) {
                preexisting = true;
                return canonicalTipDir;
            }
            Log.Write("Content-addressed TIP copy is damaged; evicting {0}", canonicalTipDir);
            try {
                List<string> ignored;
                EvictDirectoryTree(root, canonicalTipDir, trashRoot, out ignored);
            }
            catch (Exception error) {
                Log.Write("Could not evict damaged TIP directory {0}: {1}", canonicalTipDir, error.Message);
            }
            if (Directory.Exists(canonicalTipDir)) {
                string repairName = tipSha256 + "-repair-" + DateTime.UtcNow.ToString("yyyyMMddHHmmss", CultureInfo.InvariantCulture) + "-" + Guid.NewGuid().ToString("N").Substring(0, 8);
                tipDir = Native.ChildPath(tipsRoot, Path.Combine(tipsRoot, repairName));
            }
        }
        // Stage directly under Program Files\MaNongIme\tips\ so NTFS inherits ALL APPLICATION PACKAGES ACLs.
        string staging = Native.ChildPath(tipsRoot, Path.Combine(tipsRoot, ".staging-" + Guid.NewGuid().ToString("N")));
        try {
            Directory.CreateDirectory(staging);
            string stagedDll = Path.Combine(staging, tipName);
            File.Copy(sourceDll, stagedDll, false);
            if (new FileInfo(stagedDll).Length != tipIdentity.Bytes || !String.Equals(Native.Sha256(stagedDll), tipSha256, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("Staged content-addressed TIP failed integrity verification.");
            Tsf.Require(Native.Run(tool, new[] { "self-check", "--dll", stagedDll }, 120000), "Content-addressed TIP self-check failed");
            Directory.Move(staging, tipDir);
            staging = null;
            return tipDir;
        }
        finally {
            if (staging != null && Directory.Exists(staging)) Directory.Delete(Native.ChildPath(tipsRoot, staging), true);
        }
    }

    static bool IsValidTipDirectory(string tipDir, string tipName, FileIdentity tipIdentity)
    {
        try {
            if ((File.GetAttributes(tipDir) & FileAttributes.ReparsePoint) != 0) return false;
            if (Directory.GetDirectories(tipDir).Length > 0) return false;
            string[] files = Directory.GetFiles(tipDir);
            if (files.Length != 1) return false;
            string dll = files[0];
            if (!String.Equals(Path.GetFileName(dll), tipName, StringComparison.OrdinalIgnoreCase)) return false;
            if ((File.GetAttributes(dll) & FileAttributes.ReparsePoint) != 0) return false;
            return new FileInfo(dll).Length == tipIdentity.Bytes &&
                String.Equals(Native.Sha256(dll), tipIdentity.Sha256, StringComparison.OrdinalIgnoreCase);
        }
        catch (Exception) {
            return false;
        }
    }

    static string PreviousDirectory(Dictionary<string, object> state, string prefix, string dirField, string fileField)
    {
        if (state == null) return null;
        string dir = Json.Str(state, prefix + dirField);
        if (!String.IsNullOrEmpty(dir)) return dir;
        string file = Json.Str(state, prefix + fileField);
        return String.IsNullOrEmpty(file) ? null : Path.GetDirectoryName(file);
    }

    static object Previous(Dictionary<string, object> state, string prefix, string name)
    {
        return state == null ? null : Json.Field(state, prefix + name);
    }

    // engine-current.json as New-CnimeM071EngineCurrentManifest writes it; the file list comes from
    // the build, which derives it from the validated install set.
    internal static JObject EngineCurrent(string root, string versionDirectory, InstallSet set, string previousGeneration)
    {
        string versionRelative = Native.Relative(root, versionDirectory);
        if (!versionRelative.StartsWith("versions/", StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Engine generation is not below the versions directory: " + versionDirectory);
        var files = new JObject();
        foreach (string relative in Setup.EngineFiles) {
            FileIdentity entry = set.Entry(relative);
            files.Add(relative, new JObject { { "path", versionRelative + "/" + relative }, { "bytes", entry.Bytes }, { "sha256", entry.Sha256 } });
        }
        return new JObject {
            { "schema", "cnime-engine-current-v1" },
            { "schema_version", 1 },
            { "product_id", ProductId },
            { "generation_id", set.PayloadId },
            { "previous_generation_id", String.IsNullOrWhiteSpace(previousGeneration) || previousGeneration == set.PayloadId ? null : previousGeneration },
            { "activated_utc", Now() },
            { "compatibility", new JObject {
                { "windows_arch", "x86_64" },
                { "bridge_protocol_major", 1 },
                { "bridge_protocol_minor", Setup.BridgeProtocolMinor },
                { "minimum_bridge_protocol_minor", 0 },
                { "lexicon_schema", 2 },
                { "decoder_schema", 1 },
                { "rank_schema", 1 },
                { "skin_schema", 2 },
                { "nextword_schema", Setup.NextwordSchema } } },
            { "version_directory", versionRelative },
            { "install_set_manifest", new JObject {
                { "path", versionRelative + "/" + InstallSet.ManifestName },
                { "bytes", (long)set.ManifestBytes.Length },
                { "sha256", Native.Sha256(set.ManifestBytes) } } },
            { "model_payload_id", set.ModelPayloadId },
            { "files", files },
            { "signature", "not_verified_engineering" }
        };
    }

    static void WriteEngineCurrent(string root, string versionDirectory, InstallSet set, string previousGeneration)
    {
        string path = Path.Combine(root, EngineCurrentName);
        Json.WriteAtomically(path, EngineCurrent(root, versionDirectory, set, previousGeneration));
        CheckEngineCurrent(root, path, versionDirectory, set);
    }

    // The checks of Get-CnimeM071ValidatedEngineCurrent that depend on what was just written.
    internal static void CheckEngineCurrent(string root, string path, string versionDirectory, InstallSet set)
    {
        Dictionary<string, object> manifest = Json.ReadObject(path);
        if (Json.Str(manifest, "schema") != "cnime-engine-current-v1" || Json.Str(manifest, "generation_id") != set.PayloadId ||
            !Native.SamePath(Path.Combine(root, Json.Str(manifest, "version_directory").Replace('/', '\\')), versionDirectory))
            throw new InvalidDataException("engine-current.json does not select the installed generation.");
        Dictionary<string, object> identity = Json.Obj(manifest, "install_set_manifest");
        string installManifest = Path.Combine(root, Json.Str(identity, "path").Replace('/', '\\'));
        if (!Native.SamePath(installManifest, Path.Combine(versionDirectory, InstallSet.ManifestName)) ||
            new FileInfo(installManifest).Length != Json.Long(identity, "bytes") || Native.Sha256(installManifest) != Json.Str(identity, "sha256"))
            throw new InvalidDataException("engine-current.json names the wrong install-set manifest.");
        Dictionary<string, object> files = Json.Obj(manifest, "files");
        if (files.Count != Setup.EngineFiles.Length) throw new InvalidDataException("engine-current.json has the wrong file set.");
        foreach (string relative in Setup.EngineFiles) {
            Dictionary<string, object> file = Json.Obj(files, relative);
            FileIdentity expected = set.Entry(relative);
            string actual = Path.Combine(root, Json.Str(file, "path").Replace('/', '\\'));
            if (!Native.SamePath(actual, InstallSet.Local(versionDirectory, relative)) || Json.Long(file, "bytes") != expected.Bytes ||
                Json.Str(file, "sha256") != expected.Sha256 || new FileInfo(actual).Length != expected.Bytes)
                throw new InvalidDataException("engine-current.json file identity is invalid: " + relative);
        }
    }

    // Keeps the exact previous generation named by the new state; directory dates are not an identity.
    static void RemoveOldVersions(string root, string versions, string trashRoot, string versionDirectory, string previousVersionDir, string previousGeneration, Dictionary<string, object> previous)
    {
        var retained = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (string id in new[] { previousGeneration, Json.Str(previous, "current_payload_id"), Json.Str(previous, "current_install_set_payload_id") })
            if (!String.IsNullOrWhiteSpace(id)) retained.Add(id);
        foreach (string directory in Directory.GetDirectories(versions)) {
            string name = Path.GetFileName(directory);
            bool tombstone = name.StartsWith(PendingDeletePrefix, StringComparison.Ordinal);
            if (!tombstone && (Native.SamePath(directory, versionDirectory) ||
                (!String.IsNullOrEmpty(previousVersionDir) && Native.SamePath(directory, previousVersionDir)) ||
                name.StartsWith(".staging-", StringComparison.Ordinal) || retained.Contains(name))) {
                if (!Native.SamePath(directory, versionDirectory)) Log.Write("Previous generation retained: {0}", directory);
                continue;
            }
            List<string> trashed;
            EvictDirectoryTree(root, Native.ChildPath(versions, directory), trashRoot, out trashed);
            foreach (string item in trashed) Log.Write("Old version file still locked; moved to trash and scheduled for reboot deletion: {0}", item);
        }
    }

    static void RemoveOldTips(string root, string tipsRoot, string trashRoot, string currentTipDir, string previousTipDir, string previousRegisteredDll)
    {
        if (!Directory.Exists(tipsRoot)) return;
        string prevRegDir = String.IsNullOrEmpty(previousRegisteredDll) ? null : Path.GetDirectoryName(previousRegisteredDll);
        foreach (string directory in Directory.GetDirectories(tipsRoot)) {
            string name = Path.GetFileName(directory);
            if (name.StartsWith(".staging-", StringComparison.Ordinal)) continue;
            bool isRetained = Native.SamePath(directory, currentTipDir) ||
                (!String.IsNullOrEmpty(previousTipDir) && Native.SamePath(directory, previousTipDir)) ||
                (!String.IsNullOrEmpty(prevRegDir) && Native.SamePath(directory, prevRegDir));
            if (isRetained) {
                if (!Native.SamePath(directory, currentTipDir)) Log.Write("Previous TIP retained: {0}", directory);
                continue;
            }
            List<string> trashed;
            EvictDirectoryTree(root, Native.ChildPath(tipsRoot, directory), trashRoot, out trashed);
            foreach (string item in trashed) Log.Write("Old TIP still locked; moved to trash and scheduled for reboot deletion: {0}", item);
        }
    }

    internal static string[] FilterPendingRenameOperations(string[] ops, string root)
    {
        if (ops == null || ops.Length == 0 || String.IsNullOrEmpty(root)) return ops ?? new string[0];
        string fullRoot = Native.FullPath(root);
        string rootNt = @"\??\" + fullRoot;
        string rootNtPrefix = rootNt + @"\";
        string trashNtPrefix = @"\??\" + Native.FullPath(Path.Combine(fullRoot, TrashDirName)) + @"\";
        var kept = new List<string>(ops.Length);
        for (int i = 0; i + 1 < ops.Length; i += 2) {
            string source = ops[i] ?? "";
            string destination = ops[i + 1] ?? "";
            bool underRoot = String.Equals(source, rootNt, StringComparison.OrdinalIgnoreCase) ||
                source.StartsWith(rootNtPrefix, StringComparison.OrdinalIgnoreCase);
            bool underTrash = source.StartsWith(trashNtPrefix, StringComparison.OrdinalIgnoreCase);
            if (underRoot && !underTrash) continue;
            kept.Add(source);
            kept.Add(destination);
        }
        return kept.ToArray();
    }

    static void ScrubPendingRenameOperationsForRoot(string root)
    {
        try {
            using (RegistryKey hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
            using (RegistryKey key = hklm.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager", true)) {
                if (key == null) return;
                var ops = key.GetValue("PendingFileRenameOperations") as string[];
                if (ops == null || ops.Length == 0) return;
                string[] filtered = FilterPendingRenameOperations(ops, root);
                if (filtered.Length == ops.Length) return;
                if (filtered.Length == 0) key.DeleteValue("PendingFileRenameOperations", false);
                else key.SetValue("PendingFileRenameOperations", filtered, RegistryValueKind.MultiString);
                Log.Write("Scrubbed {0} stale reboot rename/delete entries under {1}.", (ops.Length - filtered.Length) / 2, root);
            }
        }
        catch (Exception error) {
            Log.Write("Could not scrub stale PendingFileRenameOperations under {0}: {1}", root, error.Message);
        }
    }
}

internal static partial class Hosts
{
    // Get-CnimeM05ModelHostLaunch: the host's command line for an install root and generation.
    internal static List<string> LaunchArguments(string installRoot, string versionDirectory, InstallSet set, string dataDirectory)
    {
        bool supervised = Setup.BridgeProtocolMinor >= 4;
        var arguments = new List<string>();
        if (supervised) arguments.AddRange(new[] { "--supervise", "true" });
        arguments.AddRange(new[] {
            "--persistent", "true",
            "--io-timeout-ms", "500",
            "--engine-current", Native.FullPath(Path.Combine(installRoot, Machine.EngineCurrentName)),
            "--user-data-store", Path.Combine(dataDirectory, "user-data.dpapi"),
            "--personalization-learning", "false",
            "--daily-use-log", Path.Combine(dataDirectory, "daily-use-observations.dpapi") });
        if (supervised) arguments.AddRange(new[] { "--input-config", Path.Combine(dataDirectory, "input-config.json") });
        return arguments;
    }
}
