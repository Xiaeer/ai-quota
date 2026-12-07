param([int]$DesktopPid, [ValidateSet('R', 'Escape')][string]$Key)

$ErrorActionPreference = 'Stop'
$process = Get-Process -Id $DesktopPid
if ($process.ProcessName -ne 'ai-quota-e2e' -or (Split-Path (Split-Path $process.Path) -Leaf) -notlike 'desktop-run-*') {
    throw 'The key probe requires the isolated AI Quota test process'
}

Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;

public static class QuotaQuickViewKey {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct GuiThreadInfo {
        public int Size, Flags;
        public IntPtr Active, Focus, Capture, MenuOwner, MoveSize, Caret;
        public Rect CaretRect;
    }
    [DllImport("user32", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32")] static extern bool GetGUIThreadInfo(uint thread, ref GuiThreadInfo info);
    [DllImport("user32")] static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] static extern uint MapVirtualKey(uint code, uint mapType);
    [DllImport("user32", SetLastError=true)]
    static extern bool PostMessage(IntPtr window, uint message, UIntPtr wParam, IntPtr lParam);

    public static void Press(uint pid, uint key) {
        IntPtr popover = IntPtr.Zero;
        uint thread = 0;
        while ((popover = FindWindowEx(IntPtr.Zero, popover, null, "AI Quota Quick View")) != IntPtr.Zero) {
            uint owner;
            thread = GetWindowThreadProcessId(popover, out owner);
            if (owner == pid) break;
        }
        if (popover == IntPtr.Zero) throw new InvalidOperationException("The test quick view is missing");

        var info = new GuiThreadInfo { Size = Marshal.SizeOf(typeof(GuiThreadInfo)) };
        var timeout = Stopwatch.StartNew();
        const uint Root = 2, KeyDown = 0x0100, KeyUp = 0x0101;
        while (timeout.ElapsedMilliseconds < 3000) {
            if (GetGUIThreadInfo(thread, ref info) && IsWindowVisible(popover) &&
                info.Active == popover && info.Focus != IntPtr.Zero && GetAncestor(info.Focus, Root) == popover) {
                // Route through the focused native HWND so WebView2 receives the keys as Windows messages.
                uint scanCode = MapVirtualKey(key, 0);
                uint lParam = 1 | (scanCode << 16);
                if (!PostMessage(info.Focus, KeyDown, new UIntPtr(key), new IntPtr((int)lParam)) ||
                    !PostMessage(info.Focus, KeyUp, new UIntPtr(key), new IntPtr(unchecked((int)(lParam | 0xc0000000)))))
                    throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
                return;
            }
            Thread.Sleep(80);
        }
        throw new InvalidOperationException("The test quick view did not receive Windows keyboard focus");
    }
}
'@

$keyCode = if ($Key -eq 'R') { 0x52 } else { 0x1b }
[QuotaQuickViewKey]::Press([uint32]$DesktopPid, [uint32]$keyCode)
