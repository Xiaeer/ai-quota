param([int]$DesktopPid, [switch]$PlaceBehindTaskbar)

$ErrorActionPreference = 'Stop'
if ((Get-Process -Id $DesktopPid).ProcessName -ne 'ai-quota-e2e') {
    throw 'The native probe requires the isolated AI Quota test process'
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class QuotaTaskbarHitTest {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; }
    [DllImport("user32", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32", SetLastError=true)]
    static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int cx, int cy, uint flags);

    public static string Inspect(uint pid, bool placeBehindTaskbar) {
        IntPtr previousDpi = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try {
            IntPtr pill = IntPtr.Zero;
            Rect pillRect = new Rect();
            while ((pill = FindWindowEx(IntPtr.Zero, pill, null, "AI Quota Pill")) != IntPtr.Zero) {
                uint owner;
                GetWindowThreadProcessId(pill, out owner);
                if (pid == owner && IsWindowVisible(pill) && GetWindowRect(pill, out pillRect)) break;
            }
            if (pill == IntPtr.Zero) throw new InvalidOperationException("The test pill is not visible");

            foreach (var cls in new[] { "Shell_TrayWnd", "Shell_SecondaryTrayWnd" }) {
                IntPtr taskbar = IntPtr.Zero;
                while ((taskbar = FindWindowEx(IntPtr.Zero, taskbar, cls, null)) != IntPtr.Zero) {
                    Rect bar;
                    if (!IsWindowVisible(taskbar) || !GetWindowRect(taskbar, out bar)) continue;
                    int left = Math.Max(pillRect.Left, bar.Left);
                    int top = Math.Max(pillRect.Top, bar.Top);
                    int right = Math.Min(pillRect.Right, bar.Right);
                    int bottom = Math.Min(pillRect.Bottom, bar.Bottom);
                    if (left >= right || top >= bottom) continue;

                    // Move only the isolated test pill behind Explorer. Leave the system taskbar alone.
                    const uint NoSize = 0x1, NoMove = 0x2, NoActivate = 0x10, NoOwnerZOrder = 0x200;
                    const uint Root = 2;
                    if (placeBehindTaskbar && !SetWindowPos(pill, taskbar, 0, 0, 0, 0,
                        NoSize | NoMove | NoActivate | NoOwnerZOrder))
                        throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());

                    var point = new Point { X = left + (right - left) / 2, Y = top + (bottom - top) / 2 };
                    int attempts = placeBehindTaskbar ? 1 : 35;
                    for (int attempt = 0; attempt < attempts; ++attempt) {
                        var target = GetAncestor(WindowFromPoint(point), Root);
                        if (target == pill) return "pill";
                        if (placeBehindTaskbar && target == taskbar) return "taskbar";
                        if (attempt + 1 < attempts) Thread.Sleep(100);
                    }
                    return "covered";
                }
            }
            return "no-overlapping-taskbar";
        } finally {
            if (previousDpi != IntPtr.Zero) SetThreadDpiAwarenessContext(previousDpi);
        }
    }
}
'@
[QuotaTaskbarHitTest]::Inspect([uint32]$DesktopPid, [bool]$PlaceBehindTaskbar)
