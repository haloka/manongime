using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

// Black-box input-method benchmark (docs/125). Types each case's pinyin into a text box through a
// real TSF input method and records the first candidate page it offers, read through the
// candidate-list UI element that TSF exposes to applications. Every case ends with Escape:
// nothing is selected or committed, so no input method learns from the run.
//   ImeBench.exe --profile NAME --cases CASES.jsonl --out RESULTS.jsonl [--with-context] [--limit N]
// NAME is a substring of the input method's description, such as 搜狗, or its CLSID in braces.
static class ImeBench
{
    [STAThread]
    static int Main(string[] args)
    {
        var options = new Options();
        for (int index = 0; index < args.Length; index++) {
            string value = index + 1 < args.Length ? args[index + 1] : null;
            switch (args[index]) {
                case "--profile": options.Profile = value; index++; break;
                case "--cases": options.Cases = value; index++; break;
                case "--out": options.Output = value; index++; break;
                case "--limit": options.Limit = Int32.Parse(value, CultureInfo.InvariantCulture); index++; break;
                case "--settle-ms": options.SettleMilliseconds = Int32.Parse(value, CultureInfo.InvariantCulture); index++; break;
                case "--key-delay-ms": options.KeyDelayMilliseconds = Int32.Parse(value, CultureInfo.InvariantCulture); index++; break;
                case "--gap-ms": options.GapMilliseconds = Int32.Parse(value, CultureInfo.InvariantCulture); index++; break;
                case "--with-context": options.WithContext = true; break;
                case "--uiless": options.UiLess = true; break;
                case "--list-profiles": options.ListProfiles = true; break;
                default:
                    Console.Error.WriteLine("Unknown argument: " + args[index]);
                    return 2;
            }
        }
        if (options.ListProfiles) {
            foreach (Profile profile in Profile.Installed()) Console.WriteLine("{0}\t{1}\t{2}", profile.Clsid, profile.Guid, profile.Description);
            return 0;
        }
        if (options.Profile == null || options.Cases == null || options.Output == null) {
            Console.Error.WriteLine("Usage: ImeBench.exe --profile NAME --cases CASES.jsonl --out RESULTS.jsonl [--with-context] [--limit N] | --list-profiles");
            return 2;
        }
        Application.EnableVisualStyles();
        var form = new BenchForm(options);
        Application.Run(form);
        return form.ExitCode;
    }
}

sealed class Options
{
    internal string Profile;
    internal string Cases;
    internal string Output;
    internal int Limit = Int32.MaxValue;
    internal int SettleMilliseconds = 250;
    internal int KeyDelayMilliseconds = 8;
    // The pause after the text box changes and before the first key.
    internal int GapMilliseconds = 300;
    internal bool WithContext;
    // Asks the input method not to draw its candidate window; some keep the element current only then.
    internal bool UiLess;
    internal bool ListProfiles;
}

sealed class Case
{
    internal string Id;
    internal string Set;
    internal string Context;
    internal string Target;
    internal string Keys;
}

// Text-service profiles registered for Simplified Chinese.
sealed class Profile
{
    internal Guid Clsid;
    internal Guid Guid;
    internal string Description;

    internal static List<Profile> Installed()
    {
        var profiles = new List<Profile>();
        using (RegistryKey tips = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\CTF\TIP")) {
            if (tips == null) return profiles;
            foreach (string clsid in tips.GetSubKeyNames()) {
                using (RegistryKey language = tips.OpenSubKey(clsid + @"\LanguageProfile\0x00000804")) {
                    if (language == null) continue;
                    foreach (string guid in language.GetSubKeyNames()) {
                        using (RegistryKey key = language.OpenSubKey(guid)) {
                            Guid parsedClsid, parsedGuid;
                            if (!Guid.TryParse(clsid, out parsedClsid) || !Guid.TryParse(guid, out parsedGuid)) continue;
                            var profile = new Profile();
                            profile.Clsid = parsedClsid;
                            profile.Guid = parsedGuid;
                            profile.Description = Convert.ToString(key.GetValue("Description")) ?? "";
                            profiles.Add(profile);
                        }
                    }
                }
            }
        }
        return profiles;
    }
}

sealed class BenchForm : Form
{
    internal int ExitCode = 1;
    readonly Options options;
    readonly TextBox box = new TextBox();
    readonly Label status = new Label();
    readonly UiSink sink = new UiSink();
    ITfThreadMgr threadManager;
    ITfUIElementMgr elements;

    internal BenchForm(Options options)
    {
        this.options = options;
        Text = "ImeBench";
        Width = 900;
        Height = 240;
        StartPosition = FormStartPosition.CenterScreen;
        TopMost = true;
        box.Dock = DockStyle.Top;
        box.Font = new Font("Microsoft YaHei UI", 16f);
        status.Dock = DockStyle.Fill;
        Controls.Add(status);
        Controls.Add(box);
        Shown += async delegate { await RunGuarded(); };
    }

    async Task RunGuarded()
    {
        try {
            await Run();
            ExitCode = 0;
        }
        catch (Exception error) {
            File.AppendAllText(options.Output + ".error.txt", error + Environment.NewLine, new UTF8Encoding(false));
            ExitCode = 1;
        }
        Close();
    }

    async Task Run()
    {
        List<Case> cases = ReadCases(options.Cases);
        Profile profile = null;
        foreach (Profile candidate in Profile.Installed()) {
            if (candidate.Description.IndexOf(options.Profile, StringComparison.OrdinalIgnoreCase) >= 0 ||
                candidate.Clsid.ToString("B").Equals(options.Profile, StringComparison.OrdinalIgnoreCase)) { profile = candidate; break; }
        }
        if (profile == null) throw new InvalidOperationException("No Simplified Chinese input method matches " + options.Profile);

        await Foreground();
        // The thread manager the text box already uses; creating another would miss its events.
        if (Native.TF_GetThreadMgr(out threadManager) != 0 || threadManager == null)
            threadManager = (ITfThreadMgr)Activator.CreateInstance(Type.GetTypeFromCLSID(Tsf.ThreadManagerClass));
        uint client;
        threadManager.Activate(out client);
        elements = (ITfUIElementMgr)threadManager;
        sink.Manager = elements;
        sink.Show = !options.UiLess;
        uint cookie;
        Guid sinkInterface = typeof(ITfUIElementSink).GUID;
        ((ITfSource)threadManager).AdviseSink(ref sinkInterface, sink, out cookie);
        var profiles = (ITfInputProcessorProfileMgr)Activator.CreateInstance(Type.GetTypeFromCLSID(Tsf.ProfilesClass));
        Guid clsid = profile.Clsid;
        Guid guid = profile.Guid;
        profiles.ActivateProfile(Tsf.InputProcessorProfile, 0x0804, ref clsid, ref guid, IntPtr.Zero,
            Tsf.ForProcess | Tsf.DontCareCurrentLanguage);
        await Task.Delay(500);
        Guid keyboard = Tsf.KeyboardCategory;
        var active = new TfInputProcessorProfile();
        profiles.GetActiveProfile(ref keyboard, ref active);
        if (active.Clsid != profile.Clsid) throw new InvalidOperationException("Could not activate " + profile.Description);

        var serializer = new JavaScriptSerializer();
        serializer.MaxJsonLength = Int32.MaxValue;
        using (var output = new StreamWriter(options.Output, false, new UTF8Encoding(false))) {
            var header = new Dictionary<string, object> {
                { "kind", "run" }, { "profile", profile.Description }, { "clsid", profile.Clsid.ToString("B") },
                { "profile_guid", profile.Guid.ToString("B") }, { "started_utc", DateTime.UtcNow.ToString("o") },
                { "machine", Environment.MachineName }, { "with_context", options.WithContext }, { "uiless", options.UiLess },
                { "key_delay_ms", options.KeyDelayMilliseconds }, { "settle_ms", options.SettleMilliseconds },
                { "gap_ms", options.GapMilliseconds }, { "cases", cases.Count }
            };
            output.WriteLine(serializer.Serialize(header));
            // The first request loads models in either input method; it is not counted.
            if (cases.Count > 0) await Probe(cases[0], false);
            int done = 0;
            foreach (Case item in cases) {
                if (done >= options.Limit) break;
                var conditions = new List<bool> { false };
                if (options.WithContext && !String.IsNullOrEmpty(item.Context)) conditions.Add(true);
                foreach (bool context in conditions) {
                    Dictionary<string, object> result = await Probe(item, context);
                    output.WriteLine(serializer.Serialize(result));
                }
                output.Flush();
                done++;
                status.Text = String.Format(CultureInfo.InvariantCulture, "{0} / {1}  {2}", done, Math.Min(cases.Count, options.Limit), item.Id);
                if (done % 50 == 0) File.WriteAllText(options.Output + ".progress", done + "/" + cases.Count, new UTF8Encoding(false));
            }
        }
        File.WriteAllText(options.Output + ".progress", "done", new UTF8Encoding(false));
        ((ITfSource)threadManager).UnadviseSink(cookie);
    }

    async Task<Dictionary<string, object>> Probe(Case item, bool withContext)
    {
        string before = withContext ? item.Context : "";
        var notes = new List<string>();
        Stopwatch watch;
        bool settled;
        for (int attempt = 0; ; attempt++) {
            bool changed = box.Text != before;
            box.Text = before;
            box.SelectionStart = before.Length;
            box.SelectionLength = 0;
            await Foreground();
            // Microsoft Pinyin drops the first key typed right after the text box was cleared.
            if (changed || attempt > 0) await Task.Delay(options.GapMilliseconds);
            sink.Reset();
            watch = Stopwatch.StartNew();
            foreach (char key in item.Keys) {
                Keyboard.Press(Keyboard.VirtualKey(key));
                await Task.Delay(options.KeyDelayMilliseconds);
            }
            settled = await Settle();
            // It sometimes ignores a whole word typed after a long text was filled in; such a
            // probe, with no event and no text at all, is typed once more.
            if (settled || attempt > 0 || sink.Calls > 0 || box.Text != before) break;
            notes.Add("retried-without-response");
        }
        if (!settled) notes.Add("no-candidate-list; sink calls " + sink.Calls + "; text " + box.Text.Substring(Math.Min(before.Length, box.Text.Length)));
        if (sink.Events.Count > 0) notes.Add("events:" + String.Join(",", sink.Events));
        double typedMilliseconds = watch.Elapsed.TotalMilliseconds;
        List<string> page = settled ? sink.Page : new List<string>();
        int total = settled ? sink.Count : -1;
        if (box.Text != before) notes.Add("text-changed-before-escape");
        Keyboard.Press(Keyboard.Escape);
        for (int wait = 0; wait < 30 && sink.Open; wait++) await Task.Delay(10);
        await Task.Delay(30);
        if (box.Text != before) {
            notes.Add("residue:" + box.Text.Substring(Math.Min(before.Length, box.Text.Length)));
            box.Text = before;
        }
        return new Dictionary<string, object> {
            { "kind", "case" }, { "case_id", item.Id }, { "set", item.Set }, { "context_used", withContext },
            { "target", item.Target }, { "keys", item.Keys }, { "page", page }, { "count", total },
            { "elapsed_ms", Math.Round(typedMilliseconds) }, { "notes", notes }
        };
    }

    // Waits until the candidate list has stopped changing for the settle time.
    async Task<bool> Settle()
    {
        var watch = Stopwatch.StartNew();
        while (watch.ElapsedMilliseconds < 5000) {
            await Task.Delay(15);
            if (sink.Seen && sink.SinceChange.ElapsedMilliseconds >= options.SettleMilliseconds) return true;
        }
        return sink.Seen;
    }

    async Task Foreground()
    {
        for (int attempt = 0; attempt < 20; attempt++) {
            if (Native.GetForegroundWindow() == Handle && box.Focused) return;
            Activate();
            Native.SetForegroundWindow(Handle);
            box.Focus();
            await Task.Delay(50);
        }
        throw new InvalidOperationException("The benchmark window could not take the keyboard focus.");
    }

    static List<Case> ReadCases(string path)
    {
        var serializer = new JavaScriptSerializer();
        var cases = new List<Case>();
        foreach (string line in File.ReadAllLines(path, Encoding.UTF8)) {
            if (line.Trim().Length == 0) continue;
            var value = (Dictionary<string, object>)serializer.DeserializeObject(line);
            var item = new Case();
            item.Id = Convert.ToString(value["case_id"]);
            item.Set = Convert.ToString(value["set"]);
            object context;
            item.Context = value.TryGetValue("context", out context) ? Convert.ToString(context) : "";
            item.Target = Convert.ToString(value["target"]);
            item.Keys = Convert.ToString(value["keys"]);
            foreach (char key in item.Keys)
                if ((key < 'a' || key > 'z') && key != '\'') throw new InvalidDataException("Unsupported key in " + item.Id + ": " + key);
            cases.Add(item);
        }
        return cases;
    }
}

// Follows the input method's UI elements; the candidate list is the one that implements
// ITfCandidateListUIElement. Its page is read during each notification, because some input
// methods replace the element afterwards. Their own windows stay visible.
[ComVisible(true)]
sealed class UiSink : ITfUIElementSink
{
    // Element IDs start at 0, so a separate flag says whether one was seen.
    internal bool Seen;
    internal uint CandidateList;
    internal bool Open;
    internal List<string> Page = new List<string>();
    internal int Count = -1;
    internal Stopwatch SinceChange = Stopwatch.StartNew();
    internal ITfUIElementMgr Manager;
    // Unusual events of the current case, for the notes.
    internal readonly List<string> Events = new List<string>();

    internal void Reset()
    {
        Seen = false;
        CandidateList = 0;
        Open = false;
        Page = new List<string>();
        Count = -1;
        Calls = 0;
        Events.Clear();
        SinceChange.Restart();
    }

    internal int Calls;
    internal bool Show = true;

    public void BeginUIElement(uint id, ref bool show)
    {
        Calls++;
        show = Show;
        Track(id);
    }

    public void UpdateUIElement(uint id)
    {
        Calls++;
        Track(id);
    }

    public void EndUIElement(uint id)
    {
        Calls++;
        if (id == CandidateList) Open = false;
        SinceChange.Restart();
    }

    void Track(uint id)
    {
        SinceChange.Restart();
        try {
            object element;
            Manager.GetUIElement(id, out element);
            var list = element as ITfCandidateListUIElement;
            if (list != null) {
                Seen = true;
                CandidateList = id;
                Open = true;
                int count;
                Page = Read(list, out count);
                Count = count;
            }
            else if (Events.Count < 8) {
                Guid kind = Guid.Empty;
                var known = element as ITfUIElement;
                if (known != null) known.GetGUID(out kind);
                Events.Add("other-element:" + kind.ToString("B"));
            }
        }
        catch (Exception error) {
            if (Events.Count < 8) Events.Add("track-failed:" + error.GetType().Name + ":" + error.Message.Replace(',', ';'));
        }
    }

    // The current page, from the element's page index when it has one, else the first five.
    static List<string> Read(ITfCandidateListUIElement list, out int total)
    {
        uint count;
        list.GetCount(out count);
        total = (int)count;
        uint start = 0;
        uint end = Math.Min(count, 5);
        try {
            uint pages;
            list.GetPageIndex(null, 0, out pages);
            if (pages > 0) {
                var index = new uint[pages];
                list.GetPageIndex(index, pages, out pages);
                uint current;
                list.GetCurrentPage(out current);
                if (current < pages) {
                    start = index[current];
                    end = current + 1 < pages ? index[current + 1] : count;
                }
            }
        }
        catch (COMException) { }
        catch (NotImplementedException) { }
        var page = new List<string>();
        for (uint index = start; index < end && index < count && page.Count < 9; index++) {
            string text;
            list.GetString(index, out text);
            page.Add(text ?? "");
        }
        return page;
    }
}

static class Keyboard
{
    internal const ushort Escape = 0x1B;

    [StructLayout(LayoutKind.Explicit, Size = 40)]
    struct Input
    {
        [FieldOffset(0)] internal uint Type;
        [FieldOffset(8)] internal ushort Key;
        [FieldOffset(10)] internal ushort Scan;
        [FieldOffset(12)] internal uint Flags;
        [FieldOffset(16)] internal uint Time;
        [FieldOffset(24)] internal IntPtr Extra;
    }

    [DllImport("user32.dll", SetLastError = true)]
    static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")]
    static extern uint MapVirtualKey(uint code, uint type);

    internal static ushort VirtualKey(char key)
    {
        if (key >= 'a' && key <= 'z') return (ushort)('A' + (key - 'a'));
        if (key == '\'') return 0xDE;
        throw new ArgumentException("Unsupported key: " + key);
    }

    internal static void Press(ushort key)
    {
        var inputs = new Input[2];
        for (int index = 0; index < 2; index++) {
            inputs[index].Type = 1;
            inputs[index].Key = key;
            inputs[index].Scan = (ushort)MapVirtualKey(key, 0);
            inputs[index].Flags = index == 0 ? 0u : 2u;
        }
        if (SendInput(2, inputs, Marshal.SizeOf(typeof(Input))) != 2) throw new InvalidOperationException("SendInput failed: " + Marshal.GetLastWin32Error());
    }
}

static class Native
{
    [DllImport("user32.dll")]
    internal static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")]
    internal static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("msctf.dll")]
    internal static extern int TF_GetThreadMgr(out ITfThreadMgr manager);
}

static class Tsf
{
    internal static readonly Guid ThreadManagerClass = new Guid("529A9E6B-6587-4F23-AB9E-9C7D683E3C50");
    internal static readonly Guid ProfilesClass = new Guid("33C53A50-F456-4884-B049-85FD643ECFED");
    internal static readonly Guid KeyboardCategory = new Guid("34745C63-B2F0-4784-8B67-5E12C8701A31");
    internal const uint InputProcessorProfile = 1;
    internal const uint ForProcess = 0x10000000;
    internal const uint DontCareCurrentLanguage = 0x00000004;
}

[StructLayout(LayoutKind.Sequential)]
struct TfInputProcessorProfile
{
    internal uint ProfileType;
    internal ushort Language;
    internal Guid Clsid;
    internal Guid Profile;
    internal Guid Category;
    internal IntPtr SubstituteLayout;
    internal uint Capabilities;
    internal IntPtr Layout;
    internal uint Flags;
}

[ComImport, Guid("aa80e801-2021-11d2-93e0-0060b067b86e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfThreadMgr
{
    void Activate(out uint clientId);
    void Deactivate();
}

[ComImport, Guid("4ea48a35-60ae-446f-8fd6-e6a8d82459f7"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfSource
{
    void AdviseSink(ref Guid riid, [MarshalAs(UnmanagedType.IUnknown)] object sink, out uint cookie);
    void UnadviseSink(uint cookie);
}

[ComImport, Guid("ea1ea136-19df-11d7-a6d2-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfUIElementSink
{
    void BeginUIElement(uint id, [MarshalAs(UnmanagedType.Bool)] ref bool show);
    void UpdateUIElement(uint id);
    void EndUIElement(uint id);
}

[ComImport, Guid("ea1ea135-19df-11d7-a6d2-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfUIElementMgr
{
    void BeginUIElement(IntPtr element, [MarshalAs(UnmanagedType.Bool)] ref bool show, out uint id);
    void UpdateUIElement(uint id);
    void EndUIElement(uint id);
    void GetUIElement(uint id, [MarshalAs(UnmanagedType.IUnknown)] out object element);
}

[ComImport, Guid("ea1ea137-19df-11d7-a6d2-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfUIElement
{
    void GetDescription([MarshalAs(UnmanagedType.BStr)] out string description);
    void GetGUID(out Guid guid);
}

[ComImport, Guid("ea1ea138-19df-11d7-a6d2-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfCandidateListUIElement
{
    void GetDescription([MarshalAs(UnmanagedType.BStr)] out string description);
    void GetGUID(out Guid guid);
    void Show([MarshalAs(UnmanagedType.Bool)] bool show);
    void IsShown([MarshalAs(UnmanagedType.Bool)] out bool shown);
    void GetUpdatedFlags(out uint flags);
    void GetDocumentMgr(out IntPtr documentManager);
    void GetCount(out uint count);
    void GetSelection(out uint index);
    void GetString(uint index, [MarshalAs(UnmanagedType.BStr)] out string text);
    void GetPageIndex([Out, MarshalAs(UnmanagedType.LPArray, SizeParamIndex = 1)] uint[] index, uint size, out uint pageCount);
    void SetPageIndex([MarshalAs(UnmanagedType.LPArray, SizeParamIndex = 1)] uint[] index, uint pageCount);
    void GetCurrentPage(out uint page);
}

[ComImport, Guid("71c6e74c-0f28-11d8-a82a-00065b84435c"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface ITfInputProcessorProfileMgr
{
    void ActivateProfile(uint profileType, ushort language, ref Guid clsid, ref Guid profile, IntPtr layout, uint flags);
    void DeactivateProfile(uint profileType, ushort language, ref Guid clsid, ref Guid profile, IntPtr layout, uint flags);
    void GetProfile(uint profileType, ushort language, ref Guid clsid, ref Guid profile, IntPtr layout, out TfInputProcessorProfile result);
    void EnumProfiles(ushort language, out IntPtr enumerator);
    void ReleaseInputProcessor(ref Guid clsid, uint flags);
    void RegisterProfile(ref Guid clsid, ushort language, ref Guid profile, [MarshalAs(UnmanagedType.LPWStr)] string description, uint length,
        [MarshalAs(UnmanagedType.LPWStr)] string iconFile, uint iconFileLength, uint iconIndex, IntPtr substitute, uint preferredLayout,
        [MarshalAs(UnmanagedType.Bool)] bool enabledByDefault, uint flags);
    void UnregisterProfile(ref Guid clsid, ushort language, ref Guid profile, uint flags);
    void GetActiveProfile(ref Guid category, ref TfInputProcessorProfile profile);
}
