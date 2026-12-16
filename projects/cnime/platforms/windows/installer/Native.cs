using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;
using Microsoft.Win32;

// P/Invoke resolves only from System32: the elevated copy of Setup.exe usually runs from Downloads,
// where a planted input.dll must not load.
[assembly: DefaultDllImportSearchPaths(DllImportSearchPath.System32)]

// Windows APIs the installer needs without PowerShell (docs/124).
internal static class Native
{
    // Adds or removes an input method in the current user's language list, like the Settings app.
    [DllImport("input.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    internal static extern bool InstallLayoutOrTip(string profile, uint flags);
    internal const uint InstallLayoutOrTipUninstall = 0x00000001;

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetDefaultDllDirectories(uint flags);
    const uint LoadLibrarySearchSystem32 = 0x00000800;

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int processId);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool QueryFullProcessImageNameW(IntPtr process, uint flags, StringBuilder name, ref int size);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);
    const uint ProcessQueryLimitedInformation = 0x1000;

    [StructLayout(LayoutKind.Sequential)]
    struct MemoryStatus
    {
        internal uint Length;
        internal uint Load;
        internal ulong TotalPhysical;
        internal ulong AvailablePhysical;
        internal ulong TotalPageFile;
        internal ulong AvailablePageFile;
        internal ulong TotalVirtual;
        internal ulong AvailableVirtual;
        internal ulong AvailableExtendedVirtual;
    }
    [DllImport("kernel32.dll")]
    static extern bool GlobalMemoryStatusEx(ref MemoryStatus status);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool MoveFileExW(string existingFileName, string newFileName, uint flags);
    const uint MoveFileDelayUntilReboot = 0x00000004;

    [DllImport("dwmapi.dll")]
    static extern int DwmSetWindowAttribute(IntPtr hwnd, int attribute, ref int value, int size);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr GetModuleHandleW(string lpModuleName);

    [DllImport("kernel32.dll")]
    static extern IntPtr FindResourceW(IntPtr hModule, IntPtr lpName, IntPtr lpType);

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    static extern int SHDefExtractIconW(
        string pszIconFile, int iIndex, uint uFlags, out IntPtr phiconLarge, out IntPtr phiconSmall, uint nIconSize);

    [DllImport("user32.dll")]
    static extern bool DestroyIcon(IntPtr hIcon);

    [DllImport("gdi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern int AddFontResourceW(string fileName);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr SendMessageTimeoutW(
        IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);

    [StructLayout(LayoutKind.Sequential)]
    internal struct NativePoint
    {
        internal int X;
        internal int Y;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct NativeRect
    {
        internal int Left;
        internal int Top;
        internal int Right;
        internal int Bottom;

        internal int Width { get { return Right - Left; } }
        internal int Height { get { return Bottom - Top; } }
    }

    [StructLayout(LayoutKind.Sequential)]
    struct MonitorInfo
    {
        internal uint Size;
        internal NativeRect Monitor;
        internal NativeRect Work;
        internal uint Flags;
    }

    internal struct DisplayMetrics
    {
        internal int Dpi;
        internal Rectangle MonitorBounds;
        internal Rectangle WorkArea;
    }

    [DllImport("user32.dll")]
    static extern uint GetDpiForWindow(IntPtr hwnd);

    [DllImport("user32.dll")]
    static extern uint GetDpiForSystem();

    [DllImport("user32.dll")]
    static extern bool GetCursorPos(out NativePoint point);

    [DllImport("user32.dll")]
    static extern IntPtr MonitorFromPoint(NativePoint pt, uint flags);

    [DllImport("user32.dll")]
    static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint flags);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern bool GetMonitorInfoW(IntPtr hMonitor, ref MonitorInfo info);

    [DllImport("shcore.dll")]
    static extern int GetDpiForMonitor(IntPtr hmonitor, int dpiType, out uint dpiX, out uint dpiY);

    [DllImport("user32.dll", SetLastError = true)]
    static extern bool AdjustWindowRectExForDpi(ref NativeRect rect, int style, bool hasMenu, int exStyle, uint dpi);

    [DllImport("user32.dll", SetLastError = true)]
    static extern bool GetWindowRect(IntPtr hwnd, out NativeRect rect);

    [DllImport("user32.dll", SetLastError = true)]
    static extern bool GetClientRect(IntPtr hwnd, out NativeRect rect);

    [DllImport("user32.dll")]
    internal static extern bool IsIconic(IntPtr hwnd);

    [DllImport("user32.dll", SetLastError = true)]
    static extern bool SetWindowPos(IntPtr hwnd, IntPtr hwndInsertAfter, int x, int y, int cx, int cy, uint flags);

    const uint MonitorDefaultToNearest = 2;
    const int MdtEffectiveDpi = 0;
    const uint SwpNoMove = 0x0002;
    const uint SwpNoZOrder = 0x0004;
    const uint SwpNoActivate = 0x0010;

    static DisplayMetrics FillDisplayFromMonitor(IntPtr monitor, int overrideDpi)
    {
        var metrics = new DisplayMetrics {
            Dpi = overrideDpi > 0 ? overrideDpi : 0,
            MonitorBounds = new Rectangle(0, 0, 1920, 1080),
            WorkArea = new Rectangle(0, 0, 1920, 1032)
        };
        if (monitor != IntPtr.Zero) {
            var info = new MonitorInfo();
            info.Size = (uint)Marshal.SizeOf(typeof(MonitorInfo));
            if (GetMonitorInfoW(monitor, ref info)) {
                if (info.Monitor.Width > 0 && info.Monitor.Height > 0) {
                    metrics.MonitorBounds = new Rectangle(info.Monitor.Left, info.Monitor.Top, info.Monitor.Width, info.Monitor.Height);
                }
                if (info.Work.Width > 0 && info.Work.Height > 0) {
                    metrics.WorkArea = new Rectangle(info.Work.Left, info.Work.Top, info.Work.Width, info.Work.Height);
                }
            }
            if (metrics.Dpi <= 0) {
                try {
                    uint dpiX;
                    uint dpiY;
                    if (GetDpiForMonitor(monitor, MdtEffectiveDpi, out dpiX, out dpiY) == 0 && dpiX > 0) {
                        metrics.Dpi = (int)dpiX;
                    }
                }
                catch (Exception) { }
            }
        }
        if (metrics.Dpi <= 0) {
            try {
                uint sysDpi = GetDpiForSystem();
                if (sysDpi > 0) metrics.Dpi = (int)sysDpi;
            }
            catch (Exception) { }
        }
        if (metrics.Dpi <= 0) metrics.Dpi = 96;
        return metrics;
    }

    internal static DisplayMetrics QueryDisplayForPoint(NativePoint pt, int overrideDpi)
    {
        IntPtr monitor = IntPtr.Zero;
        try { monitor = MonitorFromPoint(pt, MonitorDefaultToNearest); }
        catch (Exception) { }
        return FillDisplayFromMonitor(monitor, overrideDpi);
    }

    internal static DisplayMetrics QueryDisplayForCursor()
    {
        NativePoint pt;
        if (!GetCursorPos(out pt)) {
            pt.X = 0;
            pt.Y = 0;
        }
        return QueryDisplayForPoint(pt, 0);
    }

    internal static DisplayMetrics QueryDisplayForWindow(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero) return QueryDisplayForCursor();
        int dpi = 0;
        try {
            uint winDpi = GetDpiForWindow(hwnd);
            if (winDpi > 0) dpi = (int)winDpi;
        }
        catch (Exception) { }
        IntPtr monitor = IntPtr.Zero;
        try { monitor = MonitorFromWindow(hwnd, MonitorDefaultToNearest); }
        catch (Exception) { }
        return FillDisplayFromMonitor(monitor, dpi);
    }

    internal static DisplayMetrics QueryDisplayForRect(NativeRect rect, int overrideDpi)
    {
        var center = new NativePoint {
            X = rect.Left + rect.Width / 2,
            Y = rect.Top + rect.Height / 2
        };
        return QueryDisplayForPoint(center, overrideDpi);
    }

    internal static Size OuterSizeForClientAndDpi(int clientWidth, int clientHeight, int style, int exStyle, int dpi)
    {
        int safeDpi = dpi > 0 ? dpi : 96;
        var rect = new NativeRect {
            Left = 0,
            Top = 0,
            Right = clientWidth,
            Bottom = clientHeight
        };
        try {
            if (AdjustWindowRectExForDpi(ref rect, style, false, exStyle, (uint)safeDpi)) {
                return new Size(Math.Max(clientWidth, rect.Width), Math.Max(clientHeight, rect.Height));
            }
        }
        catch (Exception) { }
        int fallbackFrameW = (int)Math.Round(16.0 * safeDpi / 96.0);
        int fallbackFrameH = (int)Math.Round(39.0 * safeDpi / 96.0);
        return new Size(clientWidth + fallbackFrameW, clientHeight + fallbackFrameH);
    }

    internal static void ResizeWindowForClientDpi(
        IntPtr hwnd,
        int clientWidth,
        int clientHeight,
        int style,
        int exStyle,
        int dpi,
        NativeRect? suggestedOuter,
        Rectangle workArea,
        bool recenterInWorkArea)
    {
        if (hwnd == IntPtr.Zero || IsIconic(hwnd)) return;
        Size outer = OuterSizeForClientAndDpi(clientWidth, clientHeight, style, exStyle, dpi);
        int x = 0;
        int y = 0;
        uint flags = SwpNoZOrder | SwpNoActivate;

        if (suggestedOuter.HasValue) {
            NativeRect sug = suggestedOuter.Value;
            NativePoint cursor;
            if (sug.Width > 0 && GetCursorPos(out cursor) &&
                cursor.X >= sug.Left && cursor.X <= sug.Right &&
                cursor.Y >= sug.Top && cursor.Y <= sug.Bottom) {
                double ratioX = (double)(cursor.X - sug.Left) / (double)sug.Width;
                x = (int)Math.Round(cursor.X - ratioX * outer.Width);
                y = sug.Top;
                if (workArea.Height > 0 && y < workArea.Top) y = workArea.Top;
            }
            else {
                x = sug.Left + (sug.Width - outer.Width) / 2;
                y = sug.Top + (sug.Height - outer.Height) / 2;
                if (workArea.Width > 0 && workArea.Height > 0) {
                    if (x + outer.Width > workArea.Right) x = workArea.Right - outer.Width;
                    if (x < workArea.Left) x = workArea.Left;
                    if (y + outer.Height > workArea.Bottom) y = workArea.Bottom - outer.Height;
                    if (y < workArea.Top) y = workArea.Top;
                }
            }
        }
        else if (recenterInWorkArea && workArea.Width > 0 && workArea.Height > 0) {
            x = workArea.Left + Math.Max(0, (workArea.Width - outer.Width) / 2);
            y = workArea.Top + Math.Max(0, (workArea.Height - outer.Height) / 2);
        }
        else {
            NativeRect current;
            if (GetWindowRect(hwnd, out current)) {
                x = current.Left;
                y = current.Top;
                if (workArea.Width > 0 && workArea.Height > 0) {
                    if (y + outer.Height > workArea.Bottom) y = Math.Max(workArea.Top, workArea.Bottom - outer.Height);
                    if (x + outer.Width > workArea.Right) x = Math.Max(workArea.Left, workArea.Right - outer.Width);
                }
            }
            else {
                flags |= SwpNoMove;
            }
        }

        SetWindowPos(hwnd, IntPtr.Zero, x, y, outer.Width, outer.Height, flags);

        NativeRect actualClient;
        if (GetClientRect(hwnd, out actualClient) && actualClient.Width > 0 && actualClient.Height > 0) {
            int dx = clientWidth - actualClient.Width;
            int dy = clientHeight - actualClient.Height;
            if ((dx != 0 || dy != 0) && Math.Abs(dx) <= 64 && Math.Abs(dy) <= 96) {
                SetWindowPos(
                    hwnd,
                    IntPtr.Zero,
                    0,
                    0,
                    Math.Max(clientWidth, outer.Width + dx),
                    Math.Max(clientHeight, outer.Height + dy),
                    SwpNoMove | SwpNoZOrder | SwpNoActivate
                );
            }
        }
    }

    internal static bool ActivateSystemFont(string fontPath)
    {
        if (String.IsNullOrEmpty(fontPath) || !File.Exists(fontPath)) return false;
        int added = AddFontResourceW(fontPath);
        if (added > 0) {
            IntPtr ignored;
            SendMessageTimeoutW((IntPtr)0xFFFF, 0x001D, IntPtr.Zero, IntPtr.Zero, 0x0002, 1000, out ignored);
            return true;
        }
        return false;
    }

    internal static bool ScheduleDeleteOnReboot(string path)
    {
        if (String.IsNullOrEmpty(path)) return false;
        return MoveFileExW(path, null, MoveFileDelayUntilReboot);
    }

    internal static bool ScheduleDeleteOnRebootOnce(string path)
    {
        if (String.IsNullOrEmpty(path)) return false;
        string full = FullPath(path);
        if (IsDeleteScheduledOnReboot(full)) return true;
        return ScheduleDeleteOnReboot(full);
    }

    static bool IsDeleteScheduledOnReboot(string fullPath)
    {
        try {
            string ntPath = @"\??\" + fullPath;
            using (RegistryKey hklm = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
            using (RegistryKey key = hklm.OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager")) {
                if (key == null) return false;
                var ops = key.GetValue("PendingFileRenameOperations") as string[];
                if (ops == null) return false;
                for (int i = 0; i + 1 < ops.Length; i += 2) {
                    if (String.Equals(ops[i], ntPath, StringComparison.OrdinalIgnoreCase) &&
                        String.IsNullOrEmpty(ops[i + 1])) {
                        return true;
                    }
                }
            }
        }
        catch (Exception) { }
        return false;
    }

    internal static void ConfigureModernWindow(IntPtr hwnd, bool dark, int captionColorRef)
    {
        ConfigureModernWindow(hwnd, dark, captionColorRef, 0, false);
    }

    internal static void ConfigureModernWindow(IntPtr hwnd, bool dark, int captionColorRef, int textColorRef)
    {
        ConfigureModernWindow(hwnd, dark, captionColorRef, textColorRef, true);
    }

    static void ConfigureModernWindow(IntPtr hwnd, bool dark, int captionColorRef, int textColorRef, bool setTextColor)
    {
        if (hwnd == IntPtr.Zero) return;
        try {
            int immersive = dark ? 1 : 0;
            DwmSetWindowAttribute(hwnd, 20, ref immersive, 4);
            int corner = 2; // DWMWCP_ROUND
            DwmSetWindowAttribute(hwnd, 33, ref corner, 4);
            DwmSetWindowAttribute(hwnd, 35, ref captionColorRef, 4);
            if (setTextColor) DwmSetWindowAttribute(hwnd, 36, ref textColorRef, 4);
        }
        catch (DllNotFoundException) { }
        catch (EntryPointNotFoundException) { }
    }

    internal static bool HasEmbeddedExeIcon()
    {
        try {
            IntPtr mod = GetModuleHandleW(null);
            if (mod == IntPtr.Zero) return false;
            return FindResourceW(mod, (IntPtr)32512, (IntPtr)14) != IntPtr.Zero ||
                   FindResourceW(mod, (IntPtr)1, (IntPtr)14) != IntPtr.Zero;
        }
        catch (Exception) {
            return false;
        }
    }

    internal static Icon ExtractExeFormIcon()
    {
        try {
            if (!HasEmbeddedExeIcon()) return null;
            string exePath = Assembly.GetExecutingAssembly().Location;
            if (String.IsNullOrEmpty(exePath) || !File.Exists(exePath)) return null;
            return Icon.ExtractAssociatedIcon(exePath);
        }
        catch (Exception) {
            return null;
        }
    }

    internal static Bitmap ExtractExeIconBitmap(int pixelSize)
    {
        IntPtr largeIcon = IntPtr.Zero;
        IntPtr smallIcon = IntPtr.Zero;
        try {
            if (pixelSize <= 0 || !HasEmbeddedExeIcon()) return null;
            string exePath = Assembly.GetExecutingAssembly().Location;
            if (String.IsNullOrEmpty(exePath) || !File.Exists(exePath)) return null;
            int hr = SHDefExtractIconW(exePath, 0, 0, out largeIcon, out smallIcon, (uint)pixelSize);
            if (hr != 0 || largeIcon == IntPtr.Zero) return null;
            using (Icon icon = Icon.FromHandle(largeIcon)) {
                return icon.ToBitmap();
            }
        }
        catch (Exception) {
            return null;
        }
        finally {
            if (largeIcon != IntPtr.Zero) DestroyIcon(largeIcon);
            if (smallIcon != IntPtr.Zero) DestroyIcon(smallIcon);
        }
    }

    internal static bool IsSystemDarkTheme()
    {
        try {
            using (RegistryKey key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")) {
                if (key == null) return false;
                object val = key.GetValue("AppsUseLightTheme");
                return val != null && Convert.ToInt32(val, CultureInfo.InvariantCulture) == 0;
            }
        }
        catch (Exception) {
            return false;
        }
    }

    // Later LoadLibrary calls, including the CLR's own, skip the application directory.
    internal static void RestrictDllSearch()
    {
        SetDefaultDllDirectories(LoadLibrarySearchSystem32);
    }

    // Physical memory free now, for work that holds whole files in memory.
    // The tighter of free RAM and remaining commit: running out of commit stalls the whole machine
    // while a system-managed page file grows, even with plenty of RAM free.
    internal static long AvailableMemory()
    {
        var status = new MemoryStatus();
        status.Length = (uint)Marshal.SizeOf(typeof(MemoryStatus));
        return GlobalMemoryStatusEx(ref status) ? (long)Math.Min(Math.Min(status.AvailablePhysical, status.AvailablePageFile), Int64.MaxValue) : 1L << 30;
    }

    // Works for elevated processes, unlike Process.MainModule.
    internal static string ProcessPath(int processId)
    {
        IntPtr process = OpenProcess(ProcessQueryLimitedInformation, false, processId);
        if (process == IntPtr.Zero) return null;
        try {
            var name = new StringBuilder(32768);
            int size = name.Capacity;
            return QueryFullProcessImageNameW(process, 0, name, ref size) ? name.ToString(0, size) : null;
        }
        finally { CloseHandle(process); }
    }

    internal static string Sha256(string path)
    {
        using (var algorithm = new SHA256Cng())
        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20)) {
            return Hex(algorithm.ComputeHash(stream));
        }
    }

    internal static string Sha256(byte[] bytes)
    {
        using (var algorithm = new SHA256Cng()) return Hex(algorithm.ComputeHash(bytes));
    }

    internal static string Hex(byte[] bytes)
    {
        return BitConverter.ToString(bytes).Replace("-", "");
    }

    internal static string FullPath(string path)
    {
        return Path.GetFullPath(path).TrimEnd('\\');
    }

    internal static bool SamePath(string left, string right)
    {
        return !String.IsNullOrEmpty(left) && !String.IsNullOrEmpty(right) &&
            String.Equals(FullPath(left), FullPath(right), StringComparison.OrdinalIgnoreCase);
    }

    // The child must stay strictly below the parent; returns the normalized child.
    internal static string ChildPath(string parent, string child)
    {
        string full = FullPath(child);
        if (!full.StartsWith(FullPath(parent) + "\\", StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Path escapes the product root: " + full);
        return full;
    }

    internal static string Relative(string root, string path)
    {
        return ChildPath(root, path).Substring(FullPath(root).Length + 1).Replace('\\', '/');
    }

    // The scripts' quoting, which the host and launcher parse with the MSVC rules.
    internal static string Quote(string value)
    {
        if (value == null) return "\"\"";
        if (value.Length > 0 && value.IndexOfAny(new[] { ' ', '\t', '\r', '\n', '\v', '\f', '"' }) < 0) return value;
        var builder = new StringBuilder();
        builder.Append('"');
        int backslashes = 0;
        foreach (char ch in value) {
            if (ch == '\\') {
                backslashes++;
            }
            else if (ch == '"') {
                builder.Append('\\', backslashes * 2 + 1);
                builder.Append('"');
                backslashes = 0;
            }
            else {
                if (backslashes > 0) {
                    builder.Append('\\', backslashes);
                    backslashes = 0;
                }
                builder.Append(ch);
            }
        }
        if (backslashes > 0) builder.Append('\\', backslashes * 2);
        builder.Append('"');
        return builder.ToString();
    }

    internal static string JoinArguments(IEnumerable<string> arguments)
    {
        var parts = new List<string>();
        foreach (string argument in arguments) parts.Add(Quote(argument));
        return String.Join(" ", parts);
    }

    // A Windows (GUI subsystem) program gets no console. A console program started by the Task
    // Scheduler gets a window, and Windows Terminal keeps it visible even when asked to hide it.
    internal static bool IsWindowsGuiProgram(string path)
    {
        using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
        using (var reader = new BinaryReader(stream)) {
            if (stream.Length < 64 || reader.ReadUInt16() != 0x5A4D) return false;
            stream.Position = 0x3C;
            long header = reader.ReadInt32();
            // Signature, file header (20 bytes), then Subsystem at offset 68 of the optional header.
            if (header < 0 || header + 24 + 70 > stream.Length) return false;
            stream.Position = header;
            if (reader.ReadUInt32() != 0x00004550) return false;
            stream.Position = header + 24 + 68;
            return reader.ReadUInt16() == 2;
        }
    }

    // Runs a console tool without a window and returns its exit code and combined output.
    internal static ProcessResult Run(string file, IEnumerable<string> arguments, int timeoutMilliseconds)
    {
        var info = new ProcessStartInfo(file, JoinArguments(arguments));
        info.UseShellExecute = false;
        info.CreateNoWindow = true;
        info.RedirectStandardOutput = true;
        info.RedirectStandardError = true;
        info.StandardOutputEncoding = Encoding.UTF8;
        info.StandardErrorEncoding = Encoding.UTF8;
        info.WorkingDirectory = Path.GetDirectoryName(file);
        var output = new StringBuilder();
        var gate = new object();
        using (var process = new Process()) {
            process.StartInfo = info;
            DataReceivedEventHandler collect = delegate(object sender, DataReceivedEventArgs line) {
                if (line.Data != null) lock (gate) output.AppendLine(line.Data);
            };
            process.OutputDataReceived += collect;
            process.ErrorDataReceived += collect;
            process.Start();
            process.BeginOutputReadLine();
            process.BeginErrorReadLine();
            if (!process.WaitForExit(timeoutMilliseconds)) {
                try { process.Kill(); } catch (InvalidOperationException) { }
                throw new TimeoutException(Path.GetFileName(file) + " did not finish within " + timeoutMilliseconds + " ms.");
            }
            process.WaitForExit();
            var result = new ProcessResult();
            result.ExitCode = process.ExitCode;
            lock (gate) result.Output = output.ToString().TrimEnd();
            Log.Write("{0} {1} -> {2}{3}", Path.GetFileName(file), JoinArguments(arguments), result.ExitCode,
                result.Output.Length == 0 ? "" : Environment.NewLine + result.Output);
            return result;
        }
    }
}

internal sealed class ProcessResult
{
    internal int ExitCode;
    internal string Output;
}

// One log per process; the elevated child writes its own file next to the parent's.
internal static class Log
{
    static readonly object gate = new object();
    static string path;

    internal static void Create(string file)
    {
        // A new file only: an elevated writer must not follow a name prepared by someone else.
        using (new FileStream(file, FileMode.CreateNew, FileAccess.Write)) { }
        path = file;
    }

    internal static void Append(string file)
    {
        path = file;
    }

    internal static void Write(string format, params object[] values)
    {
        string line = DateTime.Now.ToString("HH:mm:ss.fff ", CultureInfo.InvariantCulture) +
            (values.Length == 0 ? format : String.Format(CultureInfo.InvariantCulture, format, values));
        lock (gate) {
            if (path == null) return;
            try { File.AppendAllText(path, line + Environment.NewLine, new UTF8Encoding(false)); }
            catch (IOException) { }
        }
    }
}

// Insertion-ordered JSON object, laid out the way PowerShell's ConvertTo-Json writes it.
internal sealed class JObject : IEnumerable
{
    readonly List<KeyValuePair<string, object>> fields = new List<KeyValuePair<string, object>>();
    public void Add(string key, object value) { fields.Add(new KeyValuePair<string, object>(key, value)); }
    public IEnumerator GetEnumerator() { return fields.GetEnumerator(); }
    internal IEnumerable<KeyValuePair<string, object>> Fields { get { return fields; } }
}

internal static class Json
{
    internal static Dictionary<string, object> ParseObject(string text)
    {
        var serializer = new JavaScriptSerializer();
        serializer.MaxJsonLength = Int32.MaxValue;
        serializer.RecursionLimit = 256;
        var value = serializer.DeserializeObject(text.TrimStart('﻿')) as Dictionary<string, object>;
        if (value == null) throw new InvalidDataException("Expected a JSON object.");
        return value;
    }

    internal static Dictionary<string, object> ParseObject(byte[] utf8)
    {
        return ParseObject(new UTF8Encoding(false, true).GetString(utf8));
    }

    internal static Dictionary<string, object> ReadObject(string path)
    {
        if (!File.Exists(path)) return null;
        return ParseObject(File.ReadAllText(path, Encoding.UTF8));
    }

    // Written without a byte-order mark: the host reads engine manifests with serde, which rejects one.
    internal static void WriteAtomically(string path, object value)
    {
        string temporary = Path.Combine(Path.GetDirectoryName(path), "." + Path.GetFileName(path) + ".tmp-" + Guid.NewGuid().ToString("N"));
        try {
            File.WriteAllText(temporary, Write(value) + Environment.NewLine, new UTF8Encoding(false));
            if (File.Exists(path)) File.Replace(temporary, path, null);
            else File.Move(temporary, path);
        }
        finally { if (File.Exists(temporary)) File.Delete(temporary); }
    }

    internal static string Str(IDictionary<string, object> value, string key)
    {
        object field = Field(value, key);
        return field == null ? null : Convert.ToString(field, CultureInfo.InvariantCulture);
    }

    internal static object Field(IDictionary<string, object> value, string key)
    {
        object field;
        return value != null && value.TryGetValue(key, out field) ? field : null;
    }

    internal static Dictionary<string, object> Obj(IDictionary<string, object> value, string key)
    {
        return Field(value, key) as Dictionary<string, object>;
    }

    internal static bool True(IDictionary<string, object> value, string key)
    {
        object field = Field(value, key);
        return field is bool && (bool)field;
    }

    internal static long Long(IDictionary<string, object> value, string key)
    {
        object field = Field(value, key);
        if (field == null) throw new InvalidDataException("Missing JSON number: " + key);
        return Convert.ToInt64(field, CultureInfo.InvariantCulture);
    }

    internal static string Write(object value)
    {
        var text = new StringBuilder();
        WriteValue(text, value, 0);
        return text.ToString();
    }

    static void WriteValue(StringBuilder text, object value, int depth)
    {
        if (value == null) { text.Append("null"); return; }
        if (value is string) { WriteString(text, (string)value); return; }
        if (value is bool) { text.Append((bool)value ? "true" : "false"); return; }
        var ordered = value as JObject;
        var dictionary = value as IDictionary<string, object>;
        if (ordered != null || dictionary != null) {
            var fields = ordered != null ? new List<KeyValuePair<string, object>>(ordered.Fields) : new List<KeyValuePair<string, object>>(dictionary);
            if (fields.Count == 0) { text.Append("{}"); return; }
            text.Append("{");
            for (int index = 0; index < fields.Count; index++) {
                text.Append(index == 0 ? "\n" : ",\n").Append(' ', (depth + 1) * 2);
                WriteString(text, fields[index].Key);
                text.Append(": ");
                WriteValue(text, fields[index].Value, depth + 1);
            }
            text.Append('\n').Append(' ', depth * 2).Append('}');
            return;
        }
        var list = value as IEnumerable;
        if (list != null) {
            var items = new List<object>();
            foreach (object item in list) items.Add(item);
            if (items.Count == 0) { text.Append("[]"); return; }
            text.Append("[");
            for (int index = 0; index < items.Count; index++) {
                text.Append(index == 0 ? "\n" : ",\n").Append(' ', (depth + 1) * 2);
                WriteValue(text, items[index], depth + 1);
            }
            text.Append('\n').Append(' ', depth * 2).Append(']');
            return;
        }
        text.Append(Convert.ToString(value, CultureInfo.InvariantCulture));
    }

    static void WriteString(StringBuilder text, string value)
    {
        text.Append('"');
        foreach (char character in value) {
            switch (character) {
                case '"': text.Append("\\\""); break;
                case '\\': text.Append("\\\\"); break;
                case '\n': text.Append("\\n"); break;
                case '\r': text.Append("\\r"); break;
                case '\t': text.Append("\\t"); break;
                default:
                    if (character < ' ') text.Append("\\u").Append(((int)character).ToString("x4"));
                    else text.Append(character);
                    break;
            }
        }
        text.Append('"');
    }
}
