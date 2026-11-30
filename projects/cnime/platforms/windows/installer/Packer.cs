using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading.Tasks;

// Build-time tool for the installer payload (docs/124), compiled from the same sources as
// Setup.exe so both sides share one format and one decoder.
//   Packer.exe pack OUTPUT LIST 7Z_EXE  LIST: one "published-path<TAB>source-file" per line
//   Packer.exe check PAYLOAD NEW_DIR    extracts every entry and checks its SHA-256
internal static class Packer
{
    // 7-Zip's strongest LZMA2 settings: the largest dictionary any payload file can use and the
    // longest match search, once with the default literal context and once for data laid out in
    // 4-byte units (model weights, indexes); each file keeps the smaller result. Two threads per
    // run keep each file in a single xz block.
    static readonly string[] Methods = { "LZMA2:d=256m:fb=273", "LZMA2:d=256m:fb=273:lc=0:lp=2:pb=2" };

    static int Main(string[] args)
    {
        Native.RestrictDllSearch();
        try {
            if (args.Length == 4 && args[0] == "pack") return Pack(args[1], args[2], args[3]);
            if (args.Length == 3 && args[0] == "check") return Check(args[1], args[2]);
            Console.Error.WriteLine("Usage: Packer.exe pack OUTPUT LIST 7Z_EXE | check PAYLOAD NEW_DIRECTORY");
            return 2;
        }
        catch (Exception error) {
            Console.Error.WriteLine(error);
            return 1;
        }
    }

    static int Pack(string output, string list, string sevenZip)
    {
        var files = new List<KeyValuePair<string, string>>();
        foreach (string line in File.ReadAllLines(list, Encoding.UTF8)) {
            if (line.Length == 0) continue;
            string[] parts = line.Split('\t');
            if (parts.Length != 2 || !File.Exists(parts[1])) throw new ArgumentException("Bad payload list line: " + line);
            files.Add(new KeyValuePair<string, string>(parts[0], parts[1]));
        }
        if (!File.Exists(sevenZip)) throw new FileNotFoundException("7-Zip is needed to build the payload.", sevenZip);
        var watch = Stopwatch.StartNew();

        // Each distinct content once, in list order.
        var sources = new List<string>();
        var hashes = new List<string>();
        var bySha = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);
        var entries = new List<KeyValuePair<string, int>>();
        foreach (KeyValuePair<string, string> file in files) {
            string sha = Native.Sha256(file.Value);
            int blob;
            if (!bySha.TryGetValue(sha, out blob)) {
                if (new FileInfo(file.Value).Length == 0) throw new InvalidDataException("Empty payload files are not supported: " + file.Key);
                blob = sources.Count;
                bySha.Add(sha, blob);
                sources.Add(file.Value);
                hashes.Add(sha);
            }
            entries.Add(new KeyValuePair<string, int>(file.Key, blob));
        }

        string work = output + ".xz";
        Directory.CreateDirectory(work);
        try {
            // Largest first; a run with a 256 MiB dictionary needs up to about 3 GiB.
            var options = new ParallelOptions();
            options.MaxDegreeOfParallelism = (int)Math.Max(1, Math.Min(Math.Min(8, Environment.ProcessorCount / 2), Native.AvailableMemory() / (3L << 30)));
            var runs = new List<KeyValuePair<int, int>>();
            foreach (int blob in Enumerable.Range(0, sources.Count).OrderByDescending(index => new FileInfo(sources[index]).Length))
                for (int method = 0; method < Methods.Length; method++) runs.Add(new KeyValuePair<int, int>(blob, method));
            Parallel.ForEach(runs, options, delegate(KeyValuePair<int, int> run) {
                Compress(sevenZip, sources[run.Key], Methods[run.Value], Candidate(work, run.Key, run.Value));
            });
            var packed = new string[sources.Count];
            for (int blob = 0; blob < sources.Count; blob++) packed[blob] = Choose(work, blob, sources[blob], hashes[blob]);

            using (var target = new FileStream(output, FileMode.CreateNew, FileAccess.Write))
            using (var writer = new BinaryWriter(target, Encoding.UTF8)) {
                writer.Write(Encoding.ASCII.GetBytes(Payload.Magic));
                writer.Write(sources.Count);
                for (int blob = 0; blob < sources.Count; blob++) {
                    writer.Write(new FileInfo(sources[blob]).Length);
                    writer.Write(hashes[blob]);
                    writer.Write(packed[blob] == null ? Payload.Stored : Payload.XzStream);
                    writer.Write(checked((int)new FileInfo(packed[blob] ?? sources[blob]).Length));
                }
                writer.Write(entries.Count);
                foreach (KeyValuePair<string, int> entry in entries) { writer.Write(entry.Key); writer.Write(entry.Value); }
                writer.Flush();
                for (int blob = 0; blob < sources.Count; blob++) {
                    using (var stream = new FileStream(packed[blob] ?? sources[blob], FileMode.Open, FileAccess.Read, FileShare.Read)) stream.CopyTo(target, 1 << 20);
                }
            }
            long raw = 0;
            for (int blob = 0; blob < sources.Count; blob++) raw += new FileInfo(sources[blob]).Length;
            Console.WriteLine("packed {0} entries ({1} distinct, {2:N0} bytes) into {3:N0} bytes in {4:N1} s",
                files.Count, sources.Count, raw, new FileInfo(output).Length, watch.Elapsed.TotalSeconds);
        }
        finally { Directory.Delete(work, true); }
        return 0;
    }

    static string Candidate(string work, int blob, int method)
    {
        return Path.Combine(work, blob + "." + method + ".xz");
    }

    static void Compress(string sevenZip, string source, string method, string target)
    {
        ProcessResult result = Native.Run(sevenZip, new[] { "a", "-txz", "-mx=9", "-m0=" + method, "-mmt=2", "-bso0", "-bsp0", target, source }, 3600000);
        if (result.ExitCode != 0) throw new InvalidOperationException("7-Zip failed on " + source + ": " + result.Output);
    }

    // The smallest .xz file, or null when storing the file as is is not larger. The chosen stream
    // is decoded again with Setup.exe's decoder before the payload may use it.
    static string Choose(string work, int blob, string source, string sha256)
    {
        long bytes = new FileInfo(source).Length;
        long smallest = bytes;
        int chosen = -1;
        for (int method = 0; method < Methods.Length; method++) {
            long length = new FileInfo(Candidate(work, blob, method)).Length;
            if (length < smallest) {
                chosen = method;
                smallest = length;
            }
        }
        if (chosen < 0) return null;
        string best = Candidate(work, blob, chosen);
        if (Native.Sha256(Xz.Decode(File.ReadAllBytes(best), bytes)) != sha256)
            throw new InvalidDataException("The installer's decoder does not reproduce " + source);
        Console.WriteLine("packing {0}: {1:N0} -> {2:N0} bytes with {3}", Path.GetFileName(source), bytes, smallest, Methods[chosen]);
        return best;
    }

    static int Check(string input, string directory)
    {
        if (Directory.Exists(directory) || File.Exists(directory)) throw new IOException("Choose a new directory.");
        var watch = Stopwatch.StartNew();
        long bytes = 0;
        using (var payload = new Payload(new FileStream(input, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20))) {
            var targets = new List<Payload.Target>();
            foreach (string path in payload.Paths) {
                targets.Add(new Payload.Target(path, Path.Combine(directory, path.Replace('/', '\\')), payload.Sha256(path)));
                bytes += payload.Size(path);
            }
            payload.Extract(targets);
            Console.WriteLine("extracted {0} entries, {1:N0} bytes, in {2:N1} s", payload.Paths.Count, bytes, watch.Elapsed.TotalSeconds);
        }
        return 0;
    }
}
