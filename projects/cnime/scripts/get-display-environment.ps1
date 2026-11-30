[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

if ($null -eq ('CnimeDisplayProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public sealed class CnimeDisplayRecord
{
    public string device { get; set; }
    public bool primary { get; set; }
    public int monitor_left { get; set; }
    public int monitor_top { get; set; }
    public int monitor_right { get; set; }
    public int monitor_bottom { get; set; }
    public int work_left { get; set; }
    public int work_top { get; set; }
    public int work_right { get; set; }
    public int work_bottom { get; set; }
    public uint dpi_x { get; set; }
    public uint dpi_y { get; set; }
    public int scale_percent { get; set; }
    public int refresh_rate_hz { get; set; }
}

public static class CnimeDisplayProbe
{
    private delegate bool MonitorEnumProc(IntPtr monitor, IntPtr dc, ref Rect rect, IntPtr data);

    [StructLayout(LayoutKind.Sequential)]
    private struct Rect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct MonitorInfo
    {
        public uint Size;
        public Rect Monitor;
        public Rect Work;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)]
        public string Device;
    }

    [DllImport("user32.dll")]
    private static extern bool EnumDisplayMonitors(
        IntPtr dc,
        IntPtr clip,
        MonitorEnumProc callback,
        IntPtr data);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool GetMonitorInfoW(IntPtr monitor, ref MonitorInfo info);

    [DllImport("shcore.dll")]
    private static extern int GetDpiForMonitor(
        IntPtr monitor,
        int dpiType,
        out uint dpiX,
        out uint dpiY);

    [DllImport("gdi32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr CreateDCW(
        string driver,
        string device,
        string output,
        IntPtr initData);

    [DllImport("gdi32.dll")]
    private static extern int GetDeviceCaps(IntPtr dc, int index);

    [DllImport("gdi32.dll")]
    private static extern bool DeleteDC(IntPtr dc);

    private static int ReadRefreshRate(string device)
    {
        IntPtr dc = CreateDCW("DISPLAY", device, null, IntPtr.Zero);
        if (dc == IntPtr.Zero)
        {
            return 0;
        }
        try
        {
            const int VREFRESH = 116;
            int refresh = GetDeviceCaps(dc, VREFRESH);
            return refresh > 1 ? refresh : 0;
        }
        finally
        {
            DeleteDC(dc);
        }
    }

    public static CnimeDisplayRecord[] Read()
    {
        var records = new List<CnimeDisplayRecord>();
        bool enumerated = EnumDisplayMonitors(
            IntPtr.Zero,
            IntPtr.Zero,
            delegate(IntPtr monitor, IntPtr dc, ref Rect rect, IntPtr data)
            {
                var info = new MonitorInfo { Size = (uint)Marshal.SizeOf<MonitorInfo>() };
                if (!GetMonitorInfoW(monitor, ref info))
                {
                    return true;
                }
                uint dpiX;
                uint dpiY;
                if (GetDpiForMonitor(monitor, 0, out dpiX, out dpiY) < 0)
                {
                    dpiX = 0;
                    dpiY = 0;
                }
                records.Add(new CnimeDisplayRecord
                {
                    device = info.Device,
                    primary = (info.Flags & 1) != 0,
                    monitor_left = info.Monitor.Left,
                    monitor_top = info.Monitor.Top,
                    monitor_right = info.Monitor.Right,
                    monitor_bottom = info.Monitor.Bottom,
                    work_left = info.Work.Left,
                    work_top = info.Work.Top,
                    work_right = info.Work.Right,
                    work_bottom = info.Work.Bottom,
                    dpi_x = dpiX,
                    dpi_y = dpiY,
                    scale_percent = dpiX == 0 ? 0 : (int)Math.Round(dpiX * 100.0 / 96.0),
                    refresh_rate_hz = ReadRefreshRate(info.Device)
                });
                return true;
            },
            IntPtr.Zero);
        if (!enumerated)
        {
            throw new InvalidOperationException("EnumDisplayMonitors failed");
        }
        return records.ToArray();
    }
}
'@
}

$records = @([CnimeDisplayProbe]::Read())
if ($records.Count -eq 0) {
    throw 'No active display monitor was enumerated'
}

$scales = @($records | Select-Object -ExpandProperty scale_percent -Unique)
$scope = if ($records.Count -gt 1 -and $scales.Count -gt 1) {
    'mixed_dpi_multi_monitor'
}
elseif ($records.Count -gt 1) {
    'same_dpi_multi_monitor'
}
else {
    'single_monitor'
}

[ordered]@{
    captured_utc = [DateTime]::UtcNow.ToString('o')
    monitor_count = $records.Count
    scale_scope = $scope
    monitors = $records
} | ConvertTo-Json -Depth 6
