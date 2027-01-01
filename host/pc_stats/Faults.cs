// The newest entry of the Windows crash logs, service side: `pc.fault` and
// `pc.fault_at`. The board's assistant reports each one once. Bluescreens and
// lost power are not here: they come from PcHwCtl as pc.last_down.
//
// Application log: "Application Error" 1000 (a program crashed) and
// "Application Hang" 1002 (it stopped answering). System log: WHEA-Logger
// errors (not the corrected ones, which are warnings) and "Display" 4101 (the
// graphics driver was restarted). A program that keeps crashing counts once a
// day. No file paths: they can hold the user name.
using System;
using System.Collections.Generic;
using System.Diagnostics.Eventing.Reader;
using System.Globalization;
using System.Threading;

partial class PcStats {
  const int FaultPollMs = 60000;
  const int FaultLookBackMs = 24 * 3600 * 1000;
  const string AppFaults =
    "*[System[((Provider[@Name='Application Error'] and EventID=1000) or (Provider[@Name='Application Hang'] and EventID=1002))" +
    " and TimeCreated[timediff(@SystemTime) <= {0}]]]";
  const string SystemFaults =
    "*[System[((Provider[@Name='Microsoft-Windows-WHEA-Logger'] and (Level=1 or Level=2)) or (Provider[@Name='Display'] and EventID=4101))" +
    " and TimeCreated[timediff(@SystemTime) <= {0}]]]";
  static readonly string[] FaultIgnored = { "wermgr.exe", "WerFault.exe" };

  static volatile Tuple<string, string> newestFault;   // text, local time
  static readonly Dictionary<string, DateTime> faultTold = new Dictionary<string, DateTime>();
  static DateTime faultSeen = DateTime.MinValue;

  static string FaultText(EventRecord e) {
    string P(int i) { return i < e.Properties.Count ? Convert.ToString(e.Properties[i].Value, CultureInfo.InvariantCulture) : ""; }
    string provider = e.ProviderName ?? "";
    if (provider == "Application Error") return P(0) + " crashed in " + P(3) + " (0x" + P(6).Replace("0x", "") + ")";
    if (provider == "Application Hang") return P(0) + " stopped answering and was closed";
    if (provider == "Display") return "the graphics driver stopped and was restarted";
    return "hardware error reported by Windows (WHEA event " + e.Id + ")";
  }

  static void ReadFaults(string log, string query, int backMs) {
    var found = new EventLogQuery(log, PathType.LogName, string.Format(CultureInfo.InvariantCulture, query, backMs));
    using (var reader = new EventLogReader(found)) {
      for (EventRecord e = reader.ReadEvent(); e != null; e = reader.ReadEvent()) {
        using (e) {
          DateTime at = (e.TimeCreated ?? DateTime.MinValue).ToUniversalTime();
          string text = FaultText(e);
          if (Array.Exists(FaultIgnored, n => text.StartsWith(n, StringComparison.OrdinalIgnoreCase))) continue;
          string what = text.Split('(')[0];
          DateTime told;
          if (faultTold.TryGetValue(what, out told) && at < told.AddDays(1)) continue;
          faultTold[what] = at;
          if (at <= faultSeen) continue;
          faultSeen = at;
          newestFault = Tuple.Create(text.Length > 110 ? text.Substring(0, 110) : text,
                                     at.ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss", CultureInfo.InvariantCulture));
        }
      }
    }
  }

  static void WatchFaults() {
    int backMs = FaultLookBackMs;
    bool failed = false;
    while (true) {
      try {
        ReadFaults("Application", AppFaults, backMs);
        ReadFaults("System", SystemFaults, backMs);
        backMs = FaultPollMs * 2;
        failed = false;
      } catch (Exception ex) {
        if (!failed) Log("crash log: " + ex.Message);
        failed = true;
      }
      Thread.Sleep(FaultPollMs);
    }
  }

  internal static void RunFaultTest() {
    ReadFaults("Application", AppFaults, FaultLookBackMs * 20);
    ReadFaults("System", SystemFaults, FaultLookBackMs * 20);
    var fault = newestFault;
    Console.WriteLine(fault == null ? "none" : fault.Item2 + " " + fault.Item1);
  }
}
