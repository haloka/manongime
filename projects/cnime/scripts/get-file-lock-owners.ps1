[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Path
)

$ErrorActionPreference = 'Stop'
$fullPath = (Resolve-Path -LiteralPath $Path).Path

if ($null -eq ('CnimeRestartManager' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class CnimeRestartManager
{
    private const int ErrorMoreData = 234;

    [StructLayout(LayoutKind.Sequential)]
    private struct RmUniqueProcess
    {
        public int ProcessId;
        public System.Runtime.InteropServices.ComTypes.FILETIME ProcessStartTime;
    }

    private enum RmAppType
    {
        Unknown = 0,
        MainWindow = 1,
        OtherWindow = 2,
        Service = 3,
        Explorer = 4,
        Console = 5,
        Critical = 1000
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct RmProcessInfo
    {
        public RmUniqueProcess Process;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        public string AppName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)]
        public string ServiceShortName;
        public RmAppType ApplicationType;
        public uint AppStatus;
        public uint TerminalSessionId;
        [MarshalAs(UnmanagedType.Bool)]
        public bool Restartable;
    }

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    private static extern int RmStartSession(
        out uint sessionHandle,
        int sessionFlags,
        StringBuilder sessionKey);

    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)]
    private static extern int RmRegisterResources(
        uint sessionHandle,
        uint fileCount,
        string[] fileNames,
        uint applicationCount,
        RmUniqueProcess[] applications,
        uint serviceCount,
        string[] serviceNames);

    [DllImport("rstrtmgr.dll")]
    private static extern int RmGetList(
        uint sessionHandle,
        out uint processInfoNeeded,
        ref uint processInfoCount,
        [In, Out] RmProcessInfo[] affectedApplications,
        ref uint rebootReasons);

    [DllImport("rstrtmgr.dll")]
    private static extern int RmEndSession(uint sessionHandle);

    public static int[] GetLockingProcessIds(string path)
    {
        uint session;
        var key = new StringBuilder(Guid.NewGuid().ToString("N"), 64);
        int error = RmStartSession(out session, 0, key);
        if (error != 0)
        {
            throw new Win32Exception(error, "RmStartSession failed");
        }
        try
        {
            error = RmRegisterResources(
                session,
                1,
                new[] { path },
                0,
                null,
                0,
                null);
            if (error != 0)
            {
                throw new Win32Exception(error, "RmRegisterResources failed");
            }

            for (int attempt = 0; attempt < 5; attempt++)
            {
                uint needed;
                uint count = 0;
                uint rebootReasons = 0;
                error = RmGetList(session, out needed, ref count, null, ref rebootReasons);
                if (error == 0 && needed == 0)
                {
                    return Array.Empty<int>();
                }
                if (error != ErrorMoreData)
                {
                    throw new Win32Exception(error, "RmGetList size query failed");
                }

                var applications = new RmProcessInfo[needed];
                count = needed;
                error = RmGetList(
                    session,
                    out needed,
                    ref count,
                    applications,
                    ref rebootReasons);
                if (error == ErrorMoreData)
                {
                    continue;
                }
                if (error != 0)
                {
                    throw new Win32Exception(error, "RmGetList failed");
                }

                var ids = new List<int>((int)count);
                for (int index = 0; index < count; index++)
                {
                    ids.Add(applications[index].Process.ProcessId);
                }
                return ids.ToArray();
            }
            throw new InvalidOperationException("Restart Manager process list kept changing");
        }
        finally
        {
            RmEndSession(session);
        }
    }
}
'@
}

$owners = foreach ($processId in [CnimeRestartManager]::GetLockingProcessIds($fullPath)) {
    $process = Get-Process -Id $processId -ErrorAction SilentlyContinue
    if ($null -eq $process) {
        [ordered]@{
            pid = $processId
            alive = $false
            process_name = $null
            executable = $null
            session_id = $null
        }
        continue
    }
    $executable = $null
    try { $executable = $process.Path } catch {}
    [ordered]@{
        pid = $processId
        alive = $true
        process_name = $process.ProcessName
        executable = $executable
        session_id = $process.SessionId
    }
}

[ordered]@{
    path = $fullPath
    observed_utc = [DateTime]::UtcNow.ToString('o')
    owner_count = @($owners).Count
    owners = @($owners)
} | ConvertTo-Json -Depth 5
