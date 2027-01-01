// Two things the board's assistant likes to know, read in the user half:
//
// pc.win      title of the window in front, "" when it must stay private
// media.list  name of the playlist or album Spotify plays from
//
// Windows: a private browser window is never told. Chromium browsers are asked
// through their profile button (PrivateTabs.cs) and no clear answer counts as
// private; other browsers and password managers are never told at all.
// Counters "(3) " and spinner signs in front are cut, so that a title that only
// ticks does not look like a new window.
//
// Playlist: Windows does not say it. Spotify keeps the id of what it plays from
// in its own file list_player_play_request, and its window links that id under
// the list's name. Only when the window does not show it, Spotify's public
// oEmbed page is asked for the name; that one knows public lists only.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Net.Http;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

static partial class AgyQuota {
  static readonly string[] AskedBrowsers = { "brave", "chrome", "msedge", "vivaldi", "opera", "chromium" };
  static readonly string[] UntoldPrograms = {
    "firefox", "librewolf", "zen", "waterfox", "tor", "arc", "iexplore",
    "bitwarden", "1password", "keepass", "keepassxc", "protonpass", "dashlane", "lastpass", "enpass",
    "lockapp", "logonui", "credentialuibroker",
  };
  static readonly Dictionary<IntPtr, bool> askedWindows = new Dictionary<IntPtr, bool>();   // window -> private

  static string FrontTitle() {
    IntPtr w = GetForegroundWindow();
    if (w == IntPtr.Zero) return "";
    uint pid;
    GetWindowThreadProcessId(w, out pid);
    string program;
    try { using (Process p = Process.GetProcessById((int)pid)) program = p.ProcessName.ToLowerInvariant(); } catch (Exception) { return ""; }
    if (Array.IndexOf(UntoldPrograms, program) >= 0) return "";
    if (Array.IndexOf(AskedBrowsers, program) >= 0 && IsPrivateWindow(w)) return "";
    if (program == "spotify") return "Spotify";   // its title is the song
    return PlainTitle(WindowTitle(w));
  }

  static bool IsPrivateWindow(IntPtr w) {
    bool isPrivate;
    if (askedWindows.TryGetValue(w, out isPrivate)) return isPrivate;
    bool? found = null;
    try { found = LookForAvatar(w); } catch (Exception ex) { Log("title check: " + ex.Message); }
    if (found == null) return true;
    foreach (IntPtr gone in new List<IntPtr>(askedWindows.Keys)) if (!IsWindowVisible(gone)) askedWindows.Remove(gone);
    askedWindows[w] = found.Value;
    return found.Value;
  }

  internal static string PlainTitle(string title) {
    title = Regex.Replace(CleanText(title), @"^\(\d+\+?\)\s*", "");
    int at = 0;
    while (at < title.Length && !char.IsLetterOrDigit(title, at) && "([{/\\.~#@$\"'".IndexOf(title[at]) < 0) at++;
    title = title.Substring(at);
    double number;   // a bare number would travel as a number, not as text
    return double.TryParse(title, NumberStyles.Float, CultureInfo.InvariantCulture, out number) ? "\"" + title + "\"" : title;
  }

  const int UiaValue = 30045, UiaHyperlink = 50005, UiaDescendants = 4;
  const int NameRetryMs = 10 * 60 * 1000;
  static readonly Dictionary<string, string> listNames = new Dictionary<string, string>();
  static readonly HttpClient spotifyWeb = new HttpClient { Timeout = TimeSpan.FromSeconds(10) };
  static volatile bool spotifyPlays;
  static volatile string playsFrom = "";
  static string askedList;
  static long askAgainAt;

  static string PlayRequestFile() {
    string newest = null;
    var homes = new List<string> { Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "Spotify") };
    string packages = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Packages");
    if (Directory.Exists(packages))
      foreach (string p in Directory.GetDirectories(packages, "SpotifyAB.SpotifyMusic_*")) homes.Add(Path.Combine(p, "LocalState", "Spotify"));
    foreach (string home in homes) {
      string users = Path.Combine(home, "Users");
      if (!Directory.Exists(users)) continue;
      foreach (string user in Directory.GetDirectories(users)) {
        string file = Path.Combine(user, "list_player_play_request");
        if (File.Exists(file) && (newest == null || File.GetLastWriteTimeUtc(file) > File.GetLastWriteTimeUtc(newest))) newest = file;
      }
    }
    return newest;
  }

  // "playlist/<id>", "album/<id>", "collection" (liked songs) or ""
  static string PlayingList() {
    string file = PlayRequestFile();
    if (file == null) return "";
    string text;
    using (var s = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
    using (var r = new StreamReader(s, Encoding.Latin1)) text = r.ReadToEnd();
    Match m = Regex.Match(text, "spotify:(?:(playlist|album|artist|show):([A-Za-z0-9]{22})|user:[^:\\s]+:collection)");
    return !m.Success ? "" : m.Groups[1].Success ? m.Groups[1].Value + "/" + m.Groups[2].Value : "collection";
  }

  static void FollowPlaylist() {
    if (!spotifyPlays) return;
    string list = PlayingList(), name;
    if (list.Length == 0) { playsFrom = ""; return; }
    if (list == "collection") { playsFrom = "Liked Songs"; return; }
    if (!listNames.TryGetValue(list, out name)) {
      name = LinkName(list);
      if (name == null && (askedList != list || Environment.TickCount64 >= askAgainAt)) {
        askedList = list;
        askAgainAt = Environment.TickCount64 + NameRetryMs;
        name = PublicName(list);
      }
      if (name != null) listNames[list] = name;
    }
    playsFrom = name ?? "";
  }

  static string LinkName(string list) {
    IntPtr window = IntPtr.Zero;
    foreach (Process p in Process.GetProcessesByName("Spotify")) using (p) if (p.MainWindowHandle != IntPtr.Zero) window = p.MainWindowHandle;
    if (window == IntPtr.Zero) return null;
    var uia = (IUIAutomation)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("ff48dba4-60ef-4201-aa87-54103eef594e")));
    IUIAutomationElement root, el;
    IntPtr isLink;
    IUIAutomationElementArray links;
    uia.ElementFromHandle(window, out root);
    if (root == null) return null;
    uia.CreatePropertyCondition(UiaControlType, UiaHyperlink, out isLink);
    try { root.FindAll(UiaDescendants, isLink, out links); } finally { Marshal.Release(isLink); }
    if (links == null) return null;
    int count;
    links.get_Length(out count);
    for (int i = 0; i < count; i++) {
      links.GetElement(i, out el);
      string name = CleanText(Property(el, UiaName) as string);
      if (name.Length > 0 && (Property(el, UiaValue) as string ?? "").EndsWith("/" + list, StringComparison.Ordinal)) return name;
    }
    return null;
  }

  static string PublicName(string list) {
    try {
      string json = spotifyWeb.GetStringAsync("https://open.spotify.com/oembed?url=https://open.spotify.com/" + list).GetAwaiter().GetResult();
      using (JsonDocument d = JsonDocument.Parse(json)) return CleanText(d.RootElement.GetProperty("title").GetString());
    } catch (Exception) { return null; }   // 404: a private list
  }

  // ESP32-Helper.exe --titles: what both would tell the board now, and how the cutting works
  internal static void RunTitlesTest() {
    UseParentConsole();
    spotifyPlays = true;
    try { FollowPlaylist(); } catch (Exception ex) { Console.WriteLine(ex); }
    Console.WriteLine("media.list=" + playsFrom);
    foreach (string t in new[] { "(3) Inbox", "\u2733 Claude", "\u2802 Claude", "2048", "[a] b", "" }) Console.WriteLine("'" + t + "' -> '" + PlainTitle(t) + "'");
    for (int i = 0; i < 3; i++) { Console.WriteLine("pc.win=" + FrontTitle()); System.Threading.Thread.Sleep(1000); }
  }

  [ComImport, Guid("14314595-b4bc-4055-95f2-58f2e42c9855"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IUIAutomationElementArray {
    void get_Length(out int length);
    void GetElement(int index, out IUIAutomationElement element);
  }
}
