#Requires -PSEdition Desktop

# Opens a folder in Ariadne and in the Windows Explorer, in turns, and measures both the same way:
#
#   .\docs\measure.ps1 -Ariadne .\target\release\ariadne.exe -Folder C:\Windows\System32
#
# "Complete" is the time from starting the program until its window looks the way it stays: the
# window is copied again and again, and the first copy that is the same as the last one counts.
# The very first round is left out, because it has to read programs and folder from the disk.

param(
    [Parameter(Mandatory)] [string] $Ariadne,
    [string] $Folder = "$env:windir\System32",
    [int] $Rounds = 5
)

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;

public class Result { public double Seen, Complete, Memory, Cpu; }

public static class Measure {
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr window, out RECT area);
    [DllImport("user32")] static extern bool PrintWindow(IntPtr window, IntPtr dc, int flags);
    [DllImport("user32")] static extern bool PostMessage(IntPtr window, int message, IntPtr w, IntPtr l);
    [DllImport("user32")] static extern int GetWindowThreadProcessId(IntPtr window, out int process);
    [DllImport("user32")] static extern bool SetProcessDPIAware();
    [DllImport("dwmapi")] static extern int DwmGetWindowAttribute(IntPtr window, int what, out int value, int size);

    static HashSet<IntPtr> Windows(string cls) {
        var all = new HashSet<IntPtr>();
        for (var w = FindWindowEx(IntPtr.Zero, IntPtr.Zero, cls, null); w != IntPtr.Zero; w = FindWindowEx(IntPtr.Zero, w, cls, null)) all.Add(w);
        return all;
    }

    static int[] Copy(IntPtr window) {
        RECT r; GetWindowRect(window, out r);
        int width = r.R - r.L, height = r.B - r.T;
        if (width < 300 || height < 200) return null;
        using (var bitmap = new Bitmap(width, height, PixelFormat.Format32bppRgb)) {
            using (var g = Graphics.FromImage(bitmap)) { var dc = g.GetHdc(); PrintWindow(window, dc, 2); g.ReleaseHdc(dc); }
            var data = bitmap.LockBits(new Rectangle(0, 0, width, height), ImageLockMode.ReadOnly, bitmap.PixelFormat);
            var pixels = new int[width * height];
            Marshal.Copy(data.Scan0, pixels, 0, pixels.Length);
            bitmap.UnlockBits(data);
            return pixels;
        }
    }

    // A blinking cursor does not make a difference, but a single line of the list does.
    static bool Same(int[] a, int[] b, double tolerance) {
        if (a.Length != b.Length) return false;
        int other = 0;
        for (int i = 0; i < a.Length; i++) if ((a[i] & 0xF0F0F0) != (b[i] & 0xF0F0F0)) other++;
        return other <= a.Length * tolerance;
    }

    public static Result Open(string program, string folder, string cls, int milliseconds) {
        SetProcessDPIAware();
        var before = Windows(cls);
        var running = new HashSet<int>();
        foreach (var p in Process.GetProcesses()) running.Add(p.Id);
        var copies = new List<KeyValuePair<double, int[]>>();
        var window = IntPtr.Zero;
        var clock = Stopwatch.StartNew();
        Process.Start(new ProcessStartInfo(program, "\"" + folder + "\"") { UseShellExecute = false });
        while (clock.ElapsedMilliseconds < milliseconds) {
            if (window == IntPtr.Zero) {
                foreach (var w in Windows(cls)) if (!before.Contains(w)) window = w;
                if (window == IntPtr.Zero) { Thread.Sleep(1); continue; }
            }
            int cloaked; DwmGetWindowAttribute(window, 14, out cloaked, 4);
            if (IsWindowVisible(window) && cloaked == 0) {
                double now = clock.Elapsed.TotalMilliseconds;
                var copy = Copy(window);
                if (copy != null && (copies.Count == 0 || !Same(copy, copies[copies.Count - 1].Value, 0)))
                    copies.Add(new KeyValuePair<double, int[]>(now, copy));
            }
            Thread.Sleep(4);
        }
        if (copies.Count == 0) throw new Exception("No window of " + program + " appeared");
        var result = new Result { Seen = copies[0].Key, Memory = double.NaN, Cpu = double.NaN };
        var last = copies[copies.Count - 1].Value;
        foreach (var copy in copies) if (Same(copy.Value, last, 0.004)) { result.Complete = copy.Key; break; }
        int id; GetWindowThreadProcessId(window, out id);
        // Usually each window of the Explorer has a process of its own. If not, its numbers would
        // include the desktop and the taskbar.
        if (!running.Contains(id)) using (var process = Process.GetProcessById(id)) {
            result.Memory = process.PrivateMemorySize64 / 1048576.0;
            result.Cpu = process.TotalProcessorTime.TotalMilliseconds;
        }
        PostMessage(window, 0x10, IntPtr.Zero, IntPtr.Zero);
        Thread.Sleep(700);
        return result;
    }
}
'@

$programs = [ordered]@{
    'Ariadne'          = @((Resolve-Path $Ariadne).Path, 'Ariadne', 900)
    'Windows Explorer' = @("$env:windir\explorer.exe", 'CabinetWClass', 2500)
}
$results = @{}
# Settings of its own, so that the window of an Ariadne in use stays where it is.
$env:ARIADNE_PROFILE = Join-Path $env:TEMP 'ariadne-measure'
foreach ($round in 0..$Rounds) {
    foreach ($name in $programs.Keys) {
        $result = [Measure]::Open($programs[$name][0], $Folder, $programs[$name][1], $programs[$name][2])
        if ($round) { $results[$name] += @($result) }
    }
}

function Get-Median($numbers) {
    $sorted = @($numbers | Sort-Object)
    $sorted[[math]::Floor($sorted.Count / 2)]
}

$programs.Keys | ForEach-Object {
    $all = $results[$_]
    [pscustomobject]@{
        Program         = $_
        'Visible (ms)'  = [math]::Round((Get-Median $all.Seen))
        'Complete (ms)' = [math]::Round((Get-Median $all.Complete))
        'Slowest (ms)'  = [math]::Round(($all.Complete | Measure-Object -Maximum).Maximum)
        'Memory (MB)'   = [math]::Round((Get-Median $all.Memory), 1)
        'CPU (ms)'      = [math]::Round((Get-Median $all.Cpu))
    }
} | Format-Table -AutoSize

Remove-Item -Recurse $env:ARIADNE_PROFILE -ErrorAction SilentlyContinue
Remove-Item Env:ARIADNE_PROFILE
