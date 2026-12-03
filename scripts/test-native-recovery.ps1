param([Parameter(Mandatory = $true)][string]$ProgramPath)
$ErrorActionPreference = 'Stop'
$taskProgram = (Resolve-Path -LiteralPath $ProgramPath).Path

# Exercise the shipped EXE's headless entry point against our own hidden native windows.
# No Explorer window, device, application setting or installed executable is modified.
Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

public static class NativeSpaceRecoverySmoke {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] struct Msg {
        public IntPtr Hwnd; public uint Message; public UIntPtr WParam; public IntPtr LParam;
        public uint Time; public Point Pt; public uint Private;
    }
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] struct WndClass {
        public uint Style; public IntPtr Proc; public int ClassExtra, WindowExtra;
        public IntPtr Instance, Icon, Cursor, Brush;
        public string Menu, Name;
    }
    delegate IntPtr WndProc(IntPtr h, uint msg, UIntPtr wp, IntPtr lp);
    static readonly WndProc Procedure = DefWindowProcW;
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern ushort RegisterClassW(ref WndClass c);
    [DllImport("kernel32", CharSet=CharSet.Unicode)] static extern IntPtr GetModuleHandleW(string name);
    [DllImport("kernel32")] static extern uint GetCurrentProcessId();
    [DllImport("user32")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
    [DllImport("user32", CharSet=CharSet.Unicode, SetLastError=true)] static extern IntPtr CreateWindowExW(uint ex, string cls, string title, uint style, int x, int y, int w, int h, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr data);
    [DllImport("user32")] static extern IntPtr DefWindowProcW(IntPtr h, uint msg, UIntPtr wp, IntPtr lp);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32")] static extern bool MoveWindow(IntPtr h, int x, int y, int w, int height, bool redraw);
    [DllImport("user32")] static extern int SetWindowRgn(IntPtr h, IntPtr rgn, bool redraw);
    [DllImport("user32")] static extern int GetWindowRgn(IntPtr h, IntPtr rgn);
    [DllImport("user32")] static extern bool DestroyWindow(IntPtr h);
    [DllImport("user32")] static extern bool PeekMessageW(out Msg msg, IntPtr h, uint first, uint last, uint remove);
    [DllImport("user32")] static extern bool TranslateMessage(ref Msg msg);
    [DllImport("user32")] static extern IntPtr DispatchMessageW(ref Msg msg);
    [DllImport("gdi32")] static extern IntPtr CreateRectRgn(int left, int top, int right, int bottom);
    [DllImport("gdi32")] static extern uint GetRegionData(IntPtr rgn, uint count, byte[] data);
    [DllImport("gdi32")] static extern bool DeleteObject(IntPtr h);

    public static string Run(string executable) {
        IntPtr oldDpi = SetThreadDpiAwarenessContext(new IntPtr(-4));
        IntPtr bar = IntPtr.Zero, clip = IntPtr.Zero, check = IntPtr.Zero;
        Process helper = null;
        try {
            IntPtr instance = GetModuleHandleW(null);
            foreach (string name in new[] { "WorkerW", "MSTaskSwWClass" }) {
                WndClass c = new WndClass { Name = name, Instance = instance, Proc = Marshal.GetFunctionPointerForDelegate(Procedure) };
                if (RegisterClassW(ref c) == 0) throw new Exception("Cannot register synthetic window class: " + name);
            }
            bar = CreateWindowExW(0, "STATIC", "BatteryHub recovery test", 0x80000000, -30000, -30000, 1000, 48, IntPtr.Zero, IntPtr.Zero, instance, IntPtr.Zero);
            IntPtr host = CreateWindowExW(0, "WorkerW", null, 0x40000000, 40, 0, 820, 48, bar, IntPtr.Zero, instance, IntPtr.Zero);
            IntPtr buttons = CreateWindowExW(0, "MSTaskSwWClass", null, 0x40000000, 0, 0, 820, 48, host, IntPtr.Zero, instance, IntPtr.Zero);
            if (bar == IntPtr.Zero || host == IntPtr.Zero || buttons == IntPtr.Zero) throw new Exception("Cannot create synthetic taskbar windows");

            helper = Process.Start(new ProcessStartInfo(executable, "--restore-taskbar-space") {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true
            });
            clip = CreateRectRgn(0, -0x03ffffff, 600, 0x03ffffff);
            uint regionSize = GetRegionData(clip, 0, null);
            if (regionSize == 0) throw new Exception("Cannot serialize test region");
            byte[] region = new byte[regionSize];
            if (GetRegionData(clip, regionSize, region) != regionSize) throw new Exception("Cannot read test region");
            byte[] record;
            using (MemoryStream memory = new MemoryStream()) {
                using (BinaryWriter data = new BinaryWriter(memory, System.Text.Encoding.UTF8, true)) {
                    foreach (IntPtr handle in new[] { bar, buttons, host }) data.Write((ulong)handle.ToInt64());
                    data.Write(GetCurrentProcessId()); data.Write(0); // natural trailing gap
                    foreach (int value in new[] { 0, 0, 820, 48, 0, 0, 600, 48 }) data.Write(value);
                    data.Write(0u); data.Write(0u); // original and previous regions were absent
                    data.Write(regionSize); data.Write(region);
                }
                record = memory.ToArray();
            }
            using (BinaryWriter pipe = new BinaryWriter(helper.StandardInput.BaseStream, System.Text.Encoding.UTF8, true)) {
                pipe.Write((uint)record.Length); pipe.Write(record); pipe.Flush();
            }
            if (SetWindowRgn(buttons, clip, true) == 0) throw new Exception("Cannot install test region");
            clip = IntPtr.Zero; // Windows owns it now.
            if (!MoveWindow(buttons, 0, 0, 600, 48, true)) throw new Exception("Cannot reserve test width");
            // No normal cleanup: pipe closure must cause the actual shipped helper to restore.
            helper.StandardInput.Close();
            Stopwatch timer = Stopwatch.StartNew();
            while (!helper.HasExited && timer.ElapsedMilliseconds < 10000) {
                Msg message;
                while (PeekMessageW(out message, IntPtr.Zero, 0, 0, 1)) {
                    TranslateMessage(ref message); DispatchMessageW(ref message);
                }
                Thread.Sleep(2);
            }
            if (!helper.HasExited) throw new Exception("Recovery helper timed out");
            if (helper.ExitCode != 0) throw new Exception("Recovery helper exited with " + helper.ExitCode);
            check = CreateRectRgn(0, 0, 0, 0);
            Rect final;
            if (!GetWindowRect(buttons, out final) || final.Right - final.Left != 820 || GetWindowRgn(buttons, check) != 0)
                throw new Exception("Recovery did not restore the task-list width and original region");
            return "PASS: shipped EXE restored a hidden native task list from 600 to 820 pixels and removed its orphaned region after writer-pipe closure; no Explorer interaction.";
        } finally {
            if (helper != null) { if (!helper.HasExited) helper.Kill(); helper.Dispose(); }
            if (bar != IntPtr.Zero) DestroyWindow(bar);
            if (clip != IntPtr.Zero) DeleteObject(clip);
            if (check != IntPtr.Zero) DeleteObject(check);
            if (oldDpi != IntPtr.Zero) SetThreadDpiAwarenessContext(oldDpi);
        }
    }
}
'@
[NativeSpaceRecoverySmoke]::Run($taskProgram)
