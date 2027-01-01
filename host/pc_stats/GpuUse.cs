// Which programs use the graphics cards: pc.gpu_by1 .. pc.gpu_by4, the heaviest first, as
// "RTX 3050: python.exe BetterRecall/train/train.py, 94%, 3.1 GB". Sampled every 10 s from
// Windows' own "GPU Engine" and "GPU Process Memory" counters, the ones Task Manager shows.
//
// python.exe or node.exe alone says nothing, so for an interpreter the script is added, with
// up to two folders in front. Only that: the rest of a command line can hold keys and never
// leaves this file.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Threading;
using Microsoft.Win32;

partial class PcStats {
  const int GpuUsers = 4;
  const int GpuUseMs = 10000;
  const double GpuUseMinPct = 3, GpuUseMinGb = 0.5;
  static volatile string[] gpuUse;   // null until the first sample
  static readonly Regex GpuInstance = new Regex(@"^pid_(\d+)_luid_0x([0-9a-f]+)_0x([0-9a-f]+)_", RegexOptions.IgnoreCase | RegexOptions.Compiled);
  static readonly Regex Interpreter = new Regex(@"^(python[\d.]*w?|py|node|bun|deno|ruby|perl|java|javaw)\.exe$", RegexOptions.IgnoreCase);

  [StructLayout(LayoutKind.Sequential)]
  struct ProcBasicInfo { public IntPtr Exit, Peb, Affinity, Priority, Pid, Parent; }
  [DllImport("ntdll.dll")]
  static extern int NtQueryInformationProcess(IntPtr process, int what, ref ProcBasicInfo info, int size, IntPtr got);
  [DllImport("kernel32.dll", EntryPoint = "OpenProcess")]
  static extern IntPtr OpenForRead(uint access, bool inherit, int pid);
  [DllImport("kernel32.dll")]
  static extern bool ReadProcessMemory(IntPtr process, IntPtr at, byte[] into, IntPtr size, IntPtr got);
  [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
  static extern IntPtr CommandLineToArgvW(string line, out int count);
  [DllImport("kernel32.dll")]
  static extern IntPtr LocalFree(IntPtr mem);

  static void GpuUseStart() {
    new Thread(GpuUseLoop) { IsBackground = true, Name = "gpu use", Priority = ThreadPriority.BelowNormal }.Start();
  }

  static void GpuUseLoop() {
    InstanceDataCollection before = null;
    bool failed = false;
    while (true) {
      try {
        InstanceDataCollection now = new PerformanceCounterCategory("GPU Engine").ReadCategory()["Utilization Percentage"];
        if (before != null && now != null) gpuUse = GpuUseNow(before, now);
        before = now;
        failed = false;
      } catch (Exception ex) {
        if (!failed) Log("gpu use: " + ex.GetType().Name + ": " + ex.Message);
        failed = true;
        before = null;
        gpuUse = null;
      }
      Thread.Sleep(GpuUseMs);
    }
  }

  static string[] GpuUseNow(InstanceDataCollection before, InstanceDataCollection now) {
    // per process and card: the busiest engine, as in Task Manager, and the card's own memory
    var use = new Dictionary<(int, long), (double Pct, double Gb)>();
    foreach (InstanceData d in now.Values) {
      InstanceData old = before[d.InstanceName];
      if (old == null || !GpuKey(d.InstanceName, out var key)) continue;
      double pct = CounterSample.Calculate(old.Sample, d.Sample);
      use.TryGetValue(key, out var u);
      if (pct > u.Pct) use[key] = (Math.Min(pct, 100), u.Gb);
    }
    InstanceDataCollection memory = new PerformanceCounterCategory("GPU Process Memory").ReadCategory()["Dedicated Usage"];
    if (memory != null) foreach (InstanceData d in memory.Values) {
      if (!GpuKey(d.InstanceName, out var key)) continue;
      use.TryGetValue(key, out var u);
      use[key] = (u.Pct, u.Gb + d.RawValue / 1073741824.0);
    }
    var top = new List<KeyValuePair<(int Pid, long Card), (double Pct, double Gb)>>();
    foreach (var e in use) if (e.Value.Pct >= GpuUseMinPct || e.Value.Gb >= GpuUseMinGb) top.Add(e);
    top.Sort((a, b) => (b.Value.Pct + b.Value.Gb).CompareTo(a.Value.Pct + a.Value.Gb));

    var lines = new string[GpuUsers];
    Dictionary<long, string> cards = GpuCards();
    int n = 0;
    foreach (var e in top) {
      if (n == GpuUsers) break;
      string what = ProgramName(e.Key.Pid);
      if (what == null || !cards.TryGetValue(e.Key.Card, out string card)) continue;
      lines[n++] = card + ": " + what + ", " + e.Value.Pct.ToString("0", CultureInfo.InvariantCulture) + "%, "
        + e.Value.Gb.ToString("0.0", CultureInfo.InvariantCulture) + " GB";
    }
    for (; n < GpuUsers; n++) lines[n] = "";
    return lines;
  }

  static bool GpuKey(string instance, out (int, long) key) {
    Match m = GpuInstance.Match(instance);
    key = m.Success ? (int.Parse(m.Groups[1].Value), Convert.ToInt64(m.Groups[2].Value, 16) << 32 | Convert.ToInt64(m.Groups[3].Value, 16)) : default;
    return m.Success;
  }

  // Windows gives the cards new ids at every start; entries of earlier ones stay with id 0
  static Dictionary<long, string> GpuCards() {
    var cards = new Dictionary<long, string>();
    using (RegistryKey all = Registry.LocalMachine.OpenSubKey(@"SOFTWARE\Microsoft\DirectX")) {
      if (all == null) return cards;
      foreach (string name in all.GetSubKeyNames())
        using (RegistryKey k = all.OpenSubKey(name))
          if (k?.GetValue("AdapterLuid") is long id && id != 0 && k.GetValue("Description") is string text)
            cards[id] = Regex.Replace(text, @"NVIDIA |GeForce |AMD |Radeon |\(R\)", "").Trim();
    }
    return cards;
  }

  // "game.exe", or "python.exe project/train.py" for an interpreter; null when the process is gone
  static string ProgramName(int pid) {
    string exe;
    try { using (Process p = Process.GetProcessById(pid)) exe = p.ProcessName + ".exe"; } catch { return null; }
    if (!Interpreter.IsMatch(exe)) return exe;
    try {
      string script = ScriptOf(pid, exe);
      return script == null ? exe : exe + " " + script;
    } catch { return exe; }
  }

  static string ScriptOf(int pid, string exe) {
    IntPtr process = OpenForRead(0x1010, false, pid);   // query limited information, read memory
    if (process == IntPtr.Zero) return null;
    string line, folder;
    try {
      var info = new ProcBasicInfo();
      if (NtQueryInformationProcess(process, 0, ref info, Marshal.SizeOf<ProcBasicInfo>(), IntPtr.Zero) != 0) return null;
      // the 64-bit PEB: ProcessParameters, and in it CurrentDirectory and CommandLine
      IntPtr at = (IntPtr)BitConverter.ToInt64(Peek(process, info.Peb + 0x20, 8), 0);
      folder = PeekText(process, at + 0x38);
      line = PeekText(process, at + 0x70);
    } finally { CloseHandle(process); }

    IntPtr list = CommandLineToArgvW(line, out int count);
    if (list == IntPtr.Zero) return null;
    var args = new string[count];
    try { for (int i = 0; i < count; i++) args[i] = Marshal.PtrToStringUni(Marshal.ReadIntPtr(list, i * IntPtr.Size)); }
    finally { LocalFree(list); }
    return ScriptName(args, folder, exe.StartsWith("java", StringComparison.OrdinalIgnoreCase));
  }

  static string ScriptName(string[] args, string folder, bool java) {
    for (int i = 1; i < args.Length; i++) {
      string a = args[i];
      if (java) {   // a main class tells little, and the window title does better
        if (a == "-jar" && i + 1 < args.Length) return LastParts(args[i + 1], folder);
        continue;
      }
      if (a == "-m" && i + 1 < args.Length) return LastParts("-m " + args[i + 1], folder);
      if (a == "-c" || a == "-e" || a == "-") return LastParts("inline code", folder);
      if (a == "-X" || a == "-W" || a == "-r" || a == "--require" || a == "--import") { i++; continue; }
      if (!a.StartsWith("-")) return LastParts(a, folder);
    }
    return null;
  }

  // The file with at most two folders, without the drive and the user's own folder
  static string LastParts(string file, string folder) {
    string full = Path.Combine(folder ?? "", file);
    try { full = Path.GetFullPath(full); } catch { }
    full = Regex.Replace(full, @"^[a-z]:\\(Users\\[^\\]+\\)?", "", RegexOptions.IgnoreCase);
    string[] parts = full.Split(new[] { '\\', '/' }, StringSplitOptions.RemoveEmptyEntries);
    string name = string.Join("/", parts, Math.Max(0, parts.Length - 3), Math.Min(3, parts.Length));
    return name.Length > 70 ? name.Substring(name.Length - 70) : name;
  }

  static byte[] Peek(IntPtr process, IntPtr at, int size) {
    var bytes = new byte[size];
    if (!ReadProcessMemory(process, at, bytes, (IntPtr)size, IntPtr.Zero)) throw new IOException("unreadable");
    return bytes;
  }

  static string PeekText(IntPtr process, IntPtr at) {   // a UNICODE_STRING
    byte[] s = Peek(process, at, 16);
    int size = BitConverter.ToUInt16(s, 0);
    return size == 0 ? "" : System.Text.Encoding.Unicode.GetString(Peek(process, (IntPtr)BitConverter.ToInt64(s, 8), size));
  }
}
