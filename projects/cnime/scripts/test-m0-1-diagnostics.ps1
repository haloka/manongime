[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Dll
)

$ErrorActionPreference = 'Stop'
$dllPath = [IO.Path]::GetFullPath($Dll)
if (-not (Test-Path -LiteralPath $dllPath -PathType Leaf)) {
    throw "DLL does not exist: $dllPath"
}

if ($null -eq ('CnimeM01DiagnosticProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Threading;

public static class CnimeM01DiagnosticProbe
{
    private const uint PageReadWrite = 0x04;
    private const uint FileMapWrite = 0x0002;
    private const uint FileMapRead = 0x0004;
    private const int WordCount = 16;
    private const uint Magic = 0x4D494E43;
    private const int ErrorAlreadyExists = 183;

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int DllGetClassObjectDelegate(ref Guid clsid, ref Guid iid, out IntPtr value);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int DllCanUnloadNowDelegate();

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileMappingW(
        IntPtr file,
        IntPtr attributes,
        uint protection,
        uint maximumSizeHigh,
        uint maximumSizeLow,
        string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr MapViewOfFile(
        IntPtr mapping,
        uint desiredAccess,
        uint offsetHigh,
        uint offsetLow,
        UIntPtr bytesToMap);

    [DllImport("kernel32.dll")]
    private static extern bool UnmapViewOfFile(IntPtr baseAddress);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryW(string path);

    [DllImport("kernel32.dll", CharSet = CharSet.Ansi, SetLastError = true)]
    private static extern IntPtr GetProcAddress(IntPtr module, string name);

    [DllImport("kernel32.dll")]
    private static extern bool FreeLibrary(IntPtr module);

    public static uint[] Run(string dllPath)
    {
        int processId = Environment.ProcessId;
        string mappingName = @"Local\CNIME-M0.1-Diagnostics";
        IntPtr mapping = CreateFileMappingW(
            new IntPtr(-1),
            IntPtr.Zero,
            PageReadWrite,
            0,
            WordCount * sizeof(uint),
            mappingName);
        if (mapping == IntPtr.Zero)
        {
            ThrowLastError("Cannot create diagnostic probe mapping");
        }
        int createError = Marshal.GetLastWin32Error();
        if (createError == ErrorAlreadyExists)
        {
            CloseHandle(mapping);
            throw new InvalidOperationException("Another CNIME M0.1 diagnostic collector is already active");
        }
        IntPtr view = IntPtr.Zero;
        IntPtr module = IntPtr.Zero;
        try
        {
            view = MapViewOfFile(mapping, FileMapRead | FileMapWrite, 0, 0, new UIntPtr(WordCount * sizeof(uint)));
            if (view == IntPtr.Zero)
            {
                ThrowLastError("Cannot map diagnostic probe view");
            }
            Marshal.WriteInt32(view, 12 * sizeof(uint), processId);
            Thread.MemoryBarrier();
            module = LoadLibraryW(dllPath);
            if (module == IntPtr.Zero)
            {
                ThrowLastError("Cannot load TIP DLL");
            }
            IntPtr getAddress = GetProcAddress(module, "DllGetClassObject");
            IntPtr unloadAddress = GetProcAddress(module, "DllCanUnloadNow");
            if (getAddress == IntPtr.Zero || unloadAddress == IntPtr.Zero)
            {
                ThrowLastError("Cannot resolve TIP COM exports");
            }
            var getClassObject = Marshal.GetDelegateForFunctionPointer<DllGetClassObjectDelegate>(getAddress);
            var canUnloadNow = Marshal.GetDelegateForFunctionPointer<DllCanUnloadNowDelegate>(unloadAddress);
            Guid clsid = new Guid("98CC7BDB-F291-488C-A132-845D403D5DF9");
            Guid factoryIid = new Guid("00000001-0000-0000-C000-000000000046");
            IntPtr factory;
            int result = getClassObject(ref clsid, ref factoryIid, out factory);
            if (result < 0 || factory == IntPtr.Zero)
            {
                Marshal.ThrowExceptionForHR(result);
            }
            Marshal.Release(factory);
            int unloadResult = canUnloadNow();
            if (unloadResult != 0)
            {
                throw new InvalidOperationException("DllCanUnloadNow did not return S_OK after releasing the factory");
            }
            uint[] snapshot = ReadStable(view);
            if (snapshot == null || snapshot[0] != Magic || snapshot[1] != 2)
            {
                throw new InvalidOperationException("TIP did not publish a valid diagnostic snapshot");
            }
            if (snapshot[3] != unchecked((uint)processId))
            {
                throw new InvalidOperationException("Diagnostic snapshot PID does not match the probe process");
            }
            for (int index = 4; index <= 10; index++)
            {
                if (snapshot[index] != 0)
                {
                    throw new InvalidOperationException("Diagnostic counter did not return to zero at word " + index);
                }
            }
            for (int index = 13; index <= 15; index++)
            {
                if (snapshot[index] != 0)
                {
                    throw new InvalidOperationException("M0.2 diagnostic counter did not return to zero at word " + index);
                }
            }
            if (snapshot[11] != 1)
            {
                throw new InvalidOperationException("Diagnostic snapshot did not mark the DLL unloadable");
            }
            return snapshot;
        }
        finally
        {
            if (module != IntPtr.Zero)
            {
                FreeLibrary(module);
            }
            if (view != IntPtr.Zero)
            {
                UnmapViewOfFile(view);
            }
            CloseHandle(mapping);
        }
    }

    private static uint[] ReadStable(IntPtr view)
    {
        for (int attempt = 0; attempt < 8; attempt++)
        {
            uint before = ReadWord(view, 2);
            if ((before & 1) != 0)
            {
                Thread.Yield();
                continue;
            }
            Thread.MemoryBarrier();
            uint[] words = new uint[WordCount];
            for (int index = 0; index < WordCount; index++)
            {
                words[index] = ReadWord(view, index);
            }
            Thread.MemoryBarrier();
            uint after = ReadWord(view, 2);
            if (before == after && (after & 1) == 0)
            {
                return words;
            }
        }
        return null;
    }

    private static uint ReadWord(IntPtr view, int index)
    {
        return unchecked((uint)Marshal.ReadInt32(view, index * sizeof(uint)));
    }

    private static void ThrowLastError(string message)
    {
        throw new Win32Exception(Marshal.GetLastWin32Error(), message);
    }
}
'@
}

$snapshot = [CnimeM01DiagnosticProbe]::Run($dllPath)
[ordered]@{
    diagnostic_probe = 'passed'
    schema_version = $snapshot[1]
    sequence = $snapshot[2]
    pid = $snapshot[3]
    active_objects = $snapshot[4]
    server_locks = $snapshot[5]
    key_sinks = $snapshot[6]
    thread_sinks = $snapshot[7]
    context_sinks = $snapshot[8]
    compositions = $snapshot[9]
    active_services = $snapshot[10]
    can_unload = ($snapshot[11] -eq 1)
    candidate_ui_elements = $snapshot[13]
    candidate_windows = $snapshot[14]
    pointer_captures = $snapshot[15]
} | ConvertTo-Json
