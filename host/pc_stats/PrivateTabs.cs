// May the board's assistant hear about this song? User-session half: `media.share`.
//
// Only Spotify, and Brave when nothing private is open. Windows does not say
// which window plays, so one private Brave window keeps every Brave title
// back. A window is known by its profile button in the toolbar (UI Automation
// raw view, as in BetterRecall's browser_badge.rs): class AvatarToolbarButton
// or BraveAvatarToolbarButton, with a private word in its name when private.
// Page content and tabs are not read. A window never changes between the two,
// so each is looked at until it answers and then remembered. An installed web
// app has no profile button but WebApp... parts, and cannot run private. Anything unclear
// (no button, a failed call) counts as private. Brave itself also hides the
// title of a private tab: "A site is playing media".
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static partial class AgyQuota {
  const int PrivateCheckMs = 5000;
  const int PrivateValidMs = 15000;
  const int PrivateWalkMax = 600;
  const int UiaControlType = 30003, UiaName = 30005, UiaClass = 30012;
  const int UiaDocument = 50030, UiaTabItem = 50019;
  static readonly string[] AvatarClasses = { "AvatarToolbarButton", "BraveAvatarToolbarButton" };
  static readonly string[] PrivateWords = {
    "incognito", "inkognito", "incógnito", "inprivate", "private", "privat", "privé", "privad", "tor", "ẩn danh", "riêng tư",
  };
  static readonly string[] HiddenTitles = { "a site is playing media", "trang web đang phát nội dung nghe nhìn" };

  static long braveOpenUntil;   // Environment.TickCount64: until then Brave counts as not private
  static readonly Dictionary<IntPtr, bool> braveWindows = new Dictionary<IntPtr, bool>();   // window -> private
  static volatile bool bravePlays;

  static bool MayShareMedia(string source, string title) {
    bravePlays = source == "Brave";
    spotifyPlays = source == "Spotify";
    if (source == "Spotify") return true;
    if (source != "Brave" || title.Length == 0) return false;
    if (Array.IndexOf(HiddenTitles, title.Trim().ToLowerInvariant()) >= 0) return false;
    return Environment.TickCount64 < Interlocked.Read(ref braveOpenUntil);
  }

  static void PrivateLoop() {
    while (true) {
      if (bravePlays) {
        long from = Environment.TickCount64;
        bool open = false;
        try { open = NoPrivateBrave(null); } catch (Exception ex) { Log("private check: " + ex.Message); }
        Interlocked.Exchange(ref braveOpenUntil, open ? from + PrivateValidMs : 0);
      } else {
        Interlocked.Exchange(ref braveOpenUntil, 0);
      }
      try { FollowPlaylist(); } catch (Exception ex) { Log("playlist: " + ex.Message); }
      Thread.Sleep(PrivateCheckMs);
    }
  }

  static bool NoPrivateBrave(Action<string> tell) {
    var pids = new HashSet<uint>();
    foreach (Process p in Process.GetProcessesByName("brave")) using (p) pids.Add((uint)p.Id);
    var windows = new List<IntPtr>();
    EnumWindows(delegate(IntPtr w, IntPtr _) {
      uint pid;
      GetWindowThreadProcessId(w, out pid);
      if (pids.Contains(pid) && IsWindowVisible(w) && WindowClass(w) == "Chrome_WidgetWin_1" && WindowTitle(w).Length > 0) windows.Add(w);
      return true;
    }, IntPtr.Zero);
    foreach (IntPtr gone in new List<IntPtr>(braveWindows.Keys)) if (!windows.Contains(gone)) braveWindows.Remove(gone);
    bool normal = false, doubt = false;
    foreach (IntPtr w in windows) {
      bool isPrivate;
      if (!braveWindows.TryGetValue(w, out isPrivate)) {
        bool? found = LookForAvatar(w);
        if (found == null) {
          bool floating = WindowTitle(w) == "Picture in picture";   // its own window stays open and is checked too
          if (tell != null) tell("window " + w + ": no profile button" + (floating ? " (picture in picture)" : ""));
          doubt |= !floating;
          continue;
        }
        isPrivate = braveWindows[w] = found.Value;
      }
      if (tell != null) tell("window " + w + ": " + (isPrivate ? "private" : "normal"));
      if (isPrivate) doubt = true; else normal = true;
    }
    return normal && !doubt;
  }

  // true private, false normal, null no profile button found
  static bool? LookForAvatar(IntPtr window) {
    var uia = (IUIAutomation)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("ff48dba4-60ef-4201-aa87-54103eef594e")));
    IUIAutomationElement root;
    IUIAutomationTreeWalker walker;
    uia.ElementFromHandle(window, out root);
    uia.get_RawViewWalker(out walker);
    var open = new Stack<IUIAutomationElement>();
    bool webApp = false;
    if (root != null) open.Push(root);
    for (int seen = 0; open.Count > 0 && seen < PrivateWalkMax; seen++) {
      IUIAutomationElement el = open.Pop(), next;
      if (el != root) {
        walker.GetNextSiblingElement(el, out next);
        if (next != null) open.Push(next);
      }
      string cls = Property(el, UiaClass) as string ?? "";
      if (Array.IndexOf(AvatarClasses, cls) >= 0) {
        string name = (Property(el, UiaName) as string ?? "").ToLowerInvariant();
        return Array.Exists(PrivateWords, word => word == "tor" ? name == "tor" || name.EndsWith(" tor") : name.Contains(word));
      }
      webApp |= cls.StartsWith("WebApp", StringComparison.Ordinal);
      int type = Property(el, UiaControlType) as int? ?? 0;
      if (type == UiaDocument || type == UiaTabItem || cls == "Chrome_RenderWidgetHostHWND") continue;
      walker.GetFirstChildElement(el, out next);
      if (next != null) open.Push(next);
    }
    return webApp ? false : (bool?)null;
  }

  static object Property(IUIAutomationElement el, int id) {
    object value;
    el.GetCurrentPropertyValue(id, out value);
    return value;
  }

  static string WindowClass(IntPtr w) { var b = new StringBuilder(64); GetClassNameW(w, b, b.Capacity); return b.ToString(); }
  static string WindowTitle(IntPtr w) { var b = new StringBuilder(256); GetWindowTextW(w, b, b.Capacity); return b.ToString(); }

  // Says only private or normal, never a title
  internal static void RunPrivateTest() {
    UseParentConsole();
    Console.WriteLine("Brave titles may be shared: " + NoPrivateBrave(Console.WriteLine));
  }

  delegate bool WindowFound(IntPtr window, IntPtr data);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] static extern bool EnumWindows(WindowFound found, IntPtr data);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr window, StringBuilder text, int max);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr window, StringBuilder text, int max);

  // Only the calls used; the others hold their place in the table
  [ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IUIAutomation {
    void _3(); void _4(); void _5();
    void ElementFromHandle(IntPtr window, out IUIAutomationElement element);
    void _7(); void _8(); void _9(); void _10(); void _11(); void _12(); void _13(); void _14(); void _15();
    void get_RawViewWalker(out IUIAutomationTreeWalker walker);
    void _17(); void _18(); void _19(); void _20(); void _21(); void _22();
    void CreatePropertyCondition(int property, [MarshalAs(UnmanagedType.Struct)] object value, out IntPtr condition);
  }

  [ComImport, Guid("4042c624-389c-4afc-a630-9df854a541fc"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IUIAutomationTreeWalker {
    void _3();
    void GetFirstChildElement(IUIAutomationElement element, out IUIAutomationElement first);
    void _5();
    void GetNextSiblingElement(IUIAutomationElement element, out IUIAutomationElement next);
  }

  [ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IUIAutomationElement {
    void _3(); void _4(); void _5();
    void FindAll(int scope, IntPtr condition, [MarshalAs(UnmanagedType.Interface)] out IUIAutomationElementArray found);
    void _7(); void _8(); void _9();
    void GetCurrentPropertyValue(int property, [MarshalAs(UnmanagedType.Struct)] out object value);
  }
}
