using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.ExceptionServices;
using System.Text;
using System.Threading;

// The offline payload (docs/124). Each distinct file content is stored once: as the .xz stream that
// 7-Zip wrote at its strongest settings (decoded by Xz.cs), or as is when that is not smaller.
// Packer.cs writes the format.
internal sealed class Payload : IDisposable
{
    internal const string Magic = "MNIPKG02";
    internal const byte Stored = 0;
    internal const byte XzStream = 2;
    // Files read whole for their contents, such as manifests.
    const int SmallFileBytes = 64 << 20;

    sealed class Blob
    {
        internal long Bytes;
        internal string Sha256;
        internal byte Method;
        internal int Packed;
        internal long Offset;
    }

    // One file to write: the payload path, the new file, and the SHA-256 it must have.
    internal sealed class Target
    {
        internal readonly string Path;
        internal readonly string File;
        internal readonly string Sha256;

        internal Target(string path, string file, string sha256)
        {
            Path = path;
            File = file;
            Sha256 = sha256;
        }
    }

    readonly Stream source;
    readonly long dataStart;
    readonly Dictionary<string, Blob> entries = new Dictionary<string, Blob>(StringComparer.Ordinal);
    readonly List<string> paths = new List<string>();

    internal Payload(Stream source)
    {
        this.source = source;
        var reader = new BinaryReader(source, Encoding.UTF8);
        if (Encoding.ASCII.GetString(reader.ReadBytes(Magic.Length)) != Magic) throw new InvalidDataException("Unknown payload format.");
        var blobs = new Blob[reader.ReadInt32()];
        long offset = 0;
        for (int index = 0; index < blobs.Length; index++) {
            var blob = new Blob();
            blob.Bytes = reader.ReadInt64();
            blob.Sha256 = reader.ReadString();
            blob.Method = reader.ReadByte();
            blob.Packed = reader.ReadInt32();
            blob.Offset = offset;
            if (blob.Bytes <= 0 || blob.Packed <= 0 || (blob.Method != Stored && blob.Method != XzStream) ||
                (blob.Method == Stored && blob.Packed != blob.Bytes))
                throw new InvalidDataException("Corrupt payload file table.");
            offset += blob.Packed;
            blobs[index] = blob;
        }
        int count = reader.ReadInt32();
        for (int index = 0; index < count; index++) {
            string path = reader.ReadString();
            int blob = reader.ReadInt32();
            if (blob < 0 || blob >= blobs.Length || entries.ContainsKey(path)) throw new InvalidDataException("Corrupt payload entry table.");
            entries.Add(path, blobs[blob]);
            paths.Add(path);
        }
        dataStart = source.Position;
        if (dataStart + offset != source.Length) throw new InvalidDataException("Payload size does not match its tables.");
    }

    internal IList<string> Paths { get { return paths.AsReadOnly(); } }

    internal bool Contains(string path) { return entries.ContainsKey(path); }

    internal long Size(string path) { return Entry(path).Bytes; }

    // Trustworthy once the whole payload matched the hash compiled into Setup.exe.
    internal string Sha256(string path) { return Entry(path).Sha256; }

    Blob Entry(string path)
    {
        Blob blob;
        if (!entries.TryGetValue(path, out blob)) throw new InvalidDataException("The payload has no " + path);
        return blob;
    }

    // Small files, such as manifests, which are checked before anything is written.
    internal byte[] ReadAll(string path)
    {
        if (Entry(path).Bytes > SmallFileBytes) throw new InvalidDataException(path + " is too large to read into memory.");
        return Read(path);
    }

    // Writes new files, decoding several at once. The largest start first, and the bytes held in
    // memory stay within a budget so that a machine with little free memory does not page.
    internal void Extract(IList<Target> targets)
    {
        var queue = new List<Target>(targets);
        foreach (Target target in queue) {
            if (!String.Equals(Entry(target.Path).Sha256, target.Sha256, StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The payload copy of " + target.Path + " is not the expected file.");
        }
        queue.Sort(delegate(Target left, Target right) { return Entry(right.Path).Bytes.CompareTo(Entry(left.Path).Bytes); });
        long budget = Math.Min(1L << 30, Native.AvailableMemory() / 2);
        long held = 0;
        int next = 0;
        Exception failure = null;
        var gate = new object();
        ThreadStart work = delegate {
            while (true) {
                Target target;
                long need;
                lock (gate) {
                    while (true) {
                        if (failure != null || next == queue.Count) return;
                        target = queue[next];
                        Blob blob = Entry(target.Path);
                        need = blob.Bytes + (blob.Method == Stored ? 0 : blob.Packed);
                        // One file always proceeds, however large.
                        if (held == 0 || held + need <= budget) break;
                        Monitor.Wait(gate);
                    }
                    next++;
                    held += need;
                }
                try { Write(target); }
                catch (Exception error) { lock (gate) if (failure == null) failure = error; }
                finally {
                    lock (gate) {
                        held -= need;
                        Monitor.PulseAll(gate);
                    }
                }
            }
        };
        var threads = new List<Thread>();
        for (int index = 0; index < Math.Min(Math.Min(Environment.ProcessorCount, 8), queue.Count); index++) {
            var thread = new Thread(work);
            thread.Start();
            threads.Add(thread);
        }
        foreach (Thread thread in threads) thread.Join();
        if (failure != null) ExceptionDispatchInfo.Capture(failure).Throw();
    }

    // The whole file is decoded and hashed before anything is written.
    void Write(Target target)
    {
        byte[] bytes = Read(target.Path);
        if (!String.Equals(Native.Sha256(bytes), target.Sha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Extracted " + target.Path + " does not match its SHA-256.");
        Directory.CreateDirectory(Path.GetDirectoryName(target.File));
        var output = new FileStream(target.File, FileMode.CreateNew, FileAccess.Write, FileShare.None, 1 << 20);
        bool complete = false;
        try {
            using (output) output.Write(bytes, 0, bytes.Length);
            complete = true;
        }
        finally { if (!complete) File.Delete(target.File); }
    }

    byte[] Read(string path)
    {
        Blob blob = Entry(path);
        var packed = new byte[blob.Packed];
        lock (source) {
            source.Position = dataStart + blob.Offset;
            int done = 0;
            while (done < packed.Length) {
                int read = source.Read(packed, done, packed.Length - done);
                if (read == 0) throw new EndOfStreamException("The payload ends early.");
                done += read;
            }
        }
        if (blob.Method == Stored) return packed;
        try { return Xz.Decode(packed, blob.Bytes); }
        catch (InvalidDataException error) { throw new InvalidDataException("Could not decompress " + path + ".", error); }
    }

    public void Dispose()
    {
        source.Dispose();
    }
}

internal sealed class FileIdentity
{
    internal string Path;
    internal long Bytes;
    internal string Sha256;
}

// The packaged install set, bound to the manifest hash compiled into Setup.exe. The build checked
// its full policy with Get-CnimeM05ValidatedInstallSet; here every byte is matched to that manifest.
internal sealed class InstallSet
{
    internal const string ManifestName = "install-set-manifest.json";
    internal readonly byte[] ManifestBytes;
    internal readonly string PayloadId;
    internal readonly string ModelPayloadId;
    internal readonly List<FileIdentity> Files = new List<FileIdentity>();
    readonly Dictionary<string, FileIdentity> byPath = new Dictionary<string, FileIdentity>(StringComparer.Ordinal);

    internal InstallSet(byte[] manifestBytes, string expectedSha256, string expectedPayloadId)
    {
        if (Native.Sha256(manifestBytes) != expectedSha256) throw new InvalidDataException("The install-set manifest is not the one this installer was built with.");
        ManifestBytes = manifestBytes;
        Dictionary<string, object> manifest = Json.ParseObject(manifestBytes);
        PayloadId = Json.Str(manifest, "payload_id");
        ModelPayloadId = Json.Str(manifest, "model_payload_id");
        if (PayloadId != expectedPayloadId) throw new InvalidDataException("The install-set payload ID is not the one this installer was built with.");
        foreach (object item in (object[])Json.Field(manifest, "files")) {
            var entry = (Dictionary<string, object>)item;
            var file = new FileIdentity();
            file.Path = Json.Str(entry, "path");
            file.Bytes = Json.Long(entry, "bytes");
            file.Sha256 = Json.Str(entry, "sha256");
            if (String.IsNullOrEmpty(file.Path) || file.Path.Contains("\\") || file.Path.StartsWith("/") || file.Path.Contains(":") ||
                Array.Exists(file.Path.Split('/'), delegate(string part) { return part == "" || part == "." || part == ".."; }) ||
                byPath.ContainsKey(file.Path) || file.Path == ManifestName)
                throw new InvalidDataException("Unsafe or duplicate install-set path: " + file.Path);
            Files.Add(file);
            byPath.Add(file.Path, file);
        }
    }

    internal bool Has(string path) { return byPath.ContainsKey(path); }

    internal FileIdentity Entry(string path)
    {
        FileIdentity file;
        if (!byPath.TryGetValue(path, out file)) throw new InvalidDataException("The install set has no " + path);
        return file;
    }

    // Branded entry points first; older install sets only have the internal names.
    internal string TipName { get { return Has("MaNongImeTip.dll") ? "MaNongImeTip.dll" : "ime_tip_windows.dll"; } }
    internal string ToolName { get { return Has("MaNongImeControl.exe") ? "MaNongImeControl.exe" : "cnime-tipctl.exe"; } }
    internal string HostName { get { return Has("model-runtime/MaNongImeHost.exe") ? "MaNongImeHost.exe" : "ime-host-windows.exe"; } }
    internal bool HasLauncher { get { return Has("model-runtime/MaNongImeLauncher.exe"); } }
    internal bool HasStructuredShadow { get { return Has("model-runtime/structured/ranker.int8.onnx"); } }

    internal static string Local(string root, string relative)
    {
        return Path.Combine(root, relative.Replace('/', '\\'));
    }

    // Exactly the manifest's files plus the manifest itself, each with the recorded size and hash.
    internal void Verify(string root)
    {
        root = Native.FullPath(root);
        var expected = new HashSet<string>(byPath.Keys, StringComparer.OrdinalIgnoreCase);
        expected.Add(ManifestName);
        var actual = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (string directory in Directory.EnumerateDirectories(root, "*", SearchOption.AllDirectories)) {
            if ((File.GetAttributes(directory) & FileAttributes.ReparsePoint) != 0) throw new InvalidDataException("Install set contains a link: " + directory);
        }
        foreach (string file in Directory.EnumerateFiles(root, "*", SearchOption.AllDirectories)) {
            if ((File.GetAttributes(file) & FileAttributes.ReparsePoint) != 0) throw new InvalidDataException("Install set contains a link: " + file);
            actual.Add(Native.Relative(root, file));
        }
        if (!actual.SetEquals(expected)) throw new InvalidDataException("Install-set disk contents are not exact: " + root);
        byte[] manifest = File.ReadAllBytes(Path.Combine(root, ManifestName));
        if (Native.Sha256(manifest) != Native.Sha256(ManifestBytes)) throw new InvalidDataException("Install-set manifest differs: " + root);
        foreach (FileIdentity file in Files) {
            string path = Local(root, file.Path);
            if (new FileInfo(path).Length != file.Bytes || Native.Sha256(path) != file.Sha256)
                throw new InvalidDataException("Install-set file does not match its manifest: " + file.Path);
        }
    }

    // Writes the set into a new directory from the payload; every file is hashed before it is written.
    internal void Extract(Payload payload, string prefix, string destination)
    {
        if (Directory.Exists(destination) || File.Exists(destination)) throw new IOException("Install-set destination already exists: " + destination);
        Directory.CreateDirectory(destination);
        var targets = new List<Payload.Target>();
        foreach (FileIdentity file in Files) targets.Add(new Payload.Target(prefix + file.Path, Local(destination, file.Path), file.Sha256));
        payload.Extract(targets);
        File.WriteAllBytes(Path.Combine(destination, ManifestName), ManifestBytes);
    }
}
