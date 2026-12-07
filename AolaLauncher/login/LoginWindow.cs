using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

internal sealed class LoginWindow : Form
{
    private const int InitTimeoutMs = 15000;
    private const string CallbackPath = "/play/play.html";
    private const string CallbackHost = "aola.100bt.com";

    private readonly Label status = new Label { Dock = DockStyle.Fill, TextAlign = System.Drawing.ContentAlignment.MiddleCenter };
    private readonly System.Windows.Forms.Timer watchdog = new System.Windows.Forms.Timer();
    private WebView2 browser;
    private System.Windows.Forms.Timer closer;
    private string profile;
    private int attempt;
    private bool ready;
    private bool finished;
    private bool retrying;

    // The legacy login skin puts a Flash background behind the HTML login form.
    private const string HideLegacyBackground = @"
        if (location.hostname === 'account.100bt.com' &&
            location.pathname === '/game/auth/login.html') {
            const style = document.createElement('style');
            style.textContent = 'object#myFlash, embed#myFlash { visibility: hidden !important; }';
            const parent = document.head || document.documentElement;
            if (parent) parent.appendChild(style);
            else document.addEventListener('DOMContentLoaded', () => document.head.appendChild(style), {once:true});
        }
    ";

    private static void Emit(object payload)
    {
        Console.Out.WriteLine(new JavaScriptSerializer().Serialize(payload));
        Console.Out.Flush();
    }

    private static bool IsH5Path(string path)
    {
        return path.Equals("/h5", StringComparison.OrdinalIgnoreCase)
            || path.StartsWith("/h5/", StringComparison.OrdinalIgnoreCase);
    }

    private static void TraceText(string line)
    {
        string path = Environment.GetEnvironmentVariable("AOLA_LOGIN_STAGE_LOG");
        if (path == null) return;
        try
        {
            using (var file = new FileStream(path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite))
            using (var writer = new StreamWriter(file))
                writer.WriteLine(line);
        }
        catch (IOException) { }
    }

    private static void TraceNavigation(string phase, Uri uri)
    {
        string path = Environment.GetEnvironmentVariable("AOLA_LOGIN_STAGE_LOG");
        if (path == null || uri == null) return;
        string route = "other";
        if (uri.Host == "account.100bt.com") route = "account";
        if (uri.Host == CallbackHost)
            route = uri.AbsolutePath == CallbackPath ? "flash-callback" :
                uri.AbsolutePath.StartsWith("/h5", StringComparison.OrdinalIgnoreCase) ? "h5" :
                uri.AbsolutePath == "/play/" ? "play-index" : "game-other";
        TraceText(phase + " route=" + route);
    }

    private static string ProfilePath()
    {
        string custom = Environment.GetEnvironmentVariable("AOLA_LOGIN_PROFILE");
        if (!String.IsNullOrWhiteSpace(custom)) return custom;
        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "AolaLauncherDev", "WebProfile");
    }

    // A corrupt profile makes WebView2 crash inside msedge.dll before any page loads,
    // which used to surface as an endless white window. Move it aside and start clean.
    private static void Quarantine(string folder)
    {
        try
        {
            if (Directory.Exists(folder))
                Directory.Move(folder, folder + ".broken-" + DateTime.Now.ToString("yyyyMMdd-HHmmss"));
        }
        catch
        {
            // Locked by a live browser process: the next launch will try again.
        }
    }

    private static Uri LoginTarget()
    {
        string value = Environment.GetEnvironmentVariable("AOLA_LOGIN_TARGET");
        Uri target;
        if (String.IsNullOrWhiteSpace(value) || !Uri.TryCreate(new Uri("https://aola.100bt.com/play/play.html"), value, out target)
            || (target.Scheme != "https" && target.Scheme != "http") || !target.IsDefaultPort
            || target.UserInfo.Length != 0 || !target.Host.EndsWith(".100bt.com", StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("游戏未提供有效的百田登录地址");
        return new UriBuilder(target) { Scheme = "https", Port = -1 }.Uri;
    }

    // btWebLogin only maps "login" and "register" to a tab view. The legacy launcher passed
    // action=startgame, which resolves to no view at all: the skin renders its Flash background,
    // the dispatcher gets an undefined index, and the whole window stays white on HTTP 200.
    private static Uri NormaliseAction(Uri target)
    {
        string text = target.AbsoluteUri;
        if (text.IndexOf("action=startgame", StringComparison.OrdinalIgnoreCase) < 0) return target;
        string fixedUrl = System.Text.RegularExpressions.Regex.Replace(
            text, "(action=)startgame", "$1login", System.Text.RegularExpressions.RegexOptions.IgnoreCase);
        Uri result;
        return Uri.TryCreate(fixedUrl, UriKind.Absolute, out result) ? result : target;
    }

    private LoginWindow()
    {
        Text = "奥拉星 · 正在打开官方登录";
        AutoScaleMode = System.Windows.Forms.AutoScaleMode.Dpi;
        Width = 1000;
        Height = 660;
        Controls.Add(status);
        status.Visible = false;
        watchdog.Interval = InitTimeoutMs;
        watchdog.Tick += WatchdogTick;
        Shown += delegate { Begin(ProfilePath(), false); };
        Resize += delegate { SyncBrowserBounds(); };
        FormClosed += delegate { watchdog.Stop(); DisposeBrowser(); };
    }

    private void DisposeBrowser()
    {
        WebView2 current = browser;
        browser = null;
        if (current == null) return;
        try
        {
            Controls.Remove(current);
            current.Dispose();
        }
        catch
        {
            // Already torn down by the failed attempt.
        }
    }

    // Dock=Fill normally tracks the client area, but WebView2 keeps its own rasterisation
    // size and can miss the very first layout pass. Pinning the bounds explicitly and
    // re-asserting visibility is what makes the surface actually composite.
    private void SyncBrowserBounds()
    {
        WebView2 current = browser;
        if (current == null || current.IsDisposed) return;
        System.Drawing.Rectangle area = ClientRectangle;
        if (area.Width <= 0 || area.Height <= 0) return;
        if (current.Bounds != area) current.Bounds = area;
        current.Visible = true;
        current.BringToFront();
    }

    private async void Begin(string folder, bool isRetry)
    {
        int current = ++attempt;
        ready = false;
        retrying = isRetry;
        profile = folder;
        DisposeBrowser();
        browser = new WebView2 { Dock = DockStyle.Fill };
        Controls.Add(browser);
        browser.BringToFront();
        watchdog.Stop();
        watchdog.Start();
        try
        {
            CoreWebView2Environment env = await CoreWebView2Environment.CreateAsync(null, folder);
            if (current != attempt) return;
            await browser.EnsureCoreWebView2Async(env);
            if (current != attempt) return;
            ready = true;
            watchdog.Stop();
            SyncBrowserBounds();
            await Wire(folder, isRetry, current);
        }
        catch (Exception error)
        {
            if (current != attempt) return;
            Recover(folder, isRetry, "WebView2 初始化失败：" + error.Message);
        }
    }

    private async System.Threading.Tasks.Task Wire(string folder, bool isRetry, int current)
    {
        CoreWebView2 core = browser.CoreWebView2;
        browser.DefaultBackgroundColor = System.Drawing.Color.White;
        core.Settings.AreHostObjectsAllowed = false;
        core.Settings.IsWebMessageEnabled = false;
        core.ProcessFailed += delegate(object unused, CoreWebView2ProcessFailedEventArgs failed)
        {
            TraceText("WebView2 process failure kind=" + failed.ProcessFailedKind);
            Fail("process", "WebView2 进程异常退出（" + failed.ProcessFailedKind + "），登录页面已中断。");
        };
        await core.AddScriptToExecuteOnDocumentCreatedAsync(HideLegacyBackground);
        if (current != attempt) return;
        core.NavigationStarting += NavigationStarting;
        core.NavigationCompleted += async delegate(object unused, CoreWebView2NavigationCompletedEventArgs nav)
        {
            WebView2 view = browser;
            if (view == null || finished || status.Visible) return;
            Text = nav.IsSuccess && nav.HttpStatusCode < 400
                ? "奥拉星 · " + view.Source.Host
                : "奥拉星 · 登录页面加载失败 HTTP " + nav.HttpStatusCode + " " + nav.WebErrorStatus;
            Uri committed = view.Source;
            TraceNavigation("navigation completed http=" + nav.HttpStatusCode + " status=" + nav.WebErrorStatus
                + " bounds=" + view.Width + "x" + view.Height + " visible=" + view.Visible
                + " parent=" + (view.Parent != null), committed);
            if (nav.IsSuccess && nav.HttpStatusCode >= 200 && nav.HttpStatusCode < 300
                && committed != null && committed.Scheme == "https" && committed.IsDefaultPort
                && committed.UserInfo.Length == 0 && committed.Host == CallbackHost && committed.AbsolutePath == CallbackPath)
            {
                await CompleteCallback(committed);
                return;
            }
            // The login skin is painted by btWebLogin after it fetches loginconfig.js, so the
            // DOM is still empty at NavigationCompleted. Refresh() here used to restart the
            // load and abort that XHR, which pinned the window on a blank page forever.
        };
        browser.Source = NormaliseAction(LoginTarget());
    }

    private void WatchdogTick(object sender, EventArgs args)
    {
        watchdog.Stop();
        if (ready || finished) return;
        Recover(profile != null ? profile : ProfilePath(), retrying,
            "WebView2 在 " + (InitTimeoutMs / 1000) + " 秒内没有启动。");
    }

    private void Recover(string folder, bool isRetry, string message)
    {
        if (finished) return;
        if (!isRetry)
        {
            DisposeBrowser();
            Text = "奥拉星 · 正在独立环境重试";
            Begin(folder + "-retry-" + Guid.NewGuid().ToString("N"), true);
            return;
        }
        Fail("init", message + " 已尝试重建登录环境仍失败，请检查 WebView2 运行时是否被安全软件拦截。");
    }

    private async void NavigationStarting(object sender, CoreWebView2NavigationStartingEventArgs nav)
    {
        Uri uri;
        if (!Uri.TryCreate(nav.Uri, UriKind.Absolute, out uri))
        {
            nav.Cancel = true;
            return;
        }
        // Direct movie URLs would leave the window on a blank plugin frame.
        TraceNavigation("navigation starting", uri);
        // play.html 在没有 Flash 的浏览器里会被页面脚本强制跳到 H5：
        //   if (isOfficial && !fromH5 && !hasUsableFlash()) location.href = "http://aola.100bt.com/h5/" + search;
        // 它是 http 而不是 https，所以这里不能校验 scheme / port，否则拦不住，
        // 窗口会真的停在 H5 页，play.html 的 NavigationCompleted 也永远等不到。
        if (pendingFlashCallback != null && uri.Host == CallbackHost && IsH5Path(uri.AbsolutePath))
        {
            Uri callback = pendingFlashCallback;
            nav.Cancel = true;
            if (!finished) await CompleteCallback(callback);
            return;
        }
        pendingFlashCallback = null;
        if (uri.AbsolutePath.EndsWith(".swf", StringComparison.OrdinalIgnoreCase))
        {
            nav.Cancel = true;
            return;
        }
        if (!uri.Host.Equals(CallbackHost, StringComparison.OrdinalIgnoreCase)
            || !uri.AbsolutePath.Equals(CallbackPath, StringComparison.OrdinalIgnoreCase))
        {
            return;
        }
        if (finished) return;
        if (uri.Scheme != "https" || !uri.IsDefaultPort || uri.UserInfo.Length != 0)
        {
            nav.Cancel = true;
            Fail("callback", "登录回跳地址未通过校验");
            return;
        }
        pendingFlashCallback = uri;
    }

    private Uri pendingFlashCallback;

    private async System.Threading.Tasks.Task CompleteCallback(Uri uri)
    {
        finished = true;
        Text = "奥拉星 · Flash 登录回跳";
        try
        {
            var cookies = await browser.CoreWebView2.CookieManager.GetCookiesAsync(uri.AbsoluteUri);
            // The session cookie is HttpOnly, which only means JavaScript cannot read it.
            // These cookies are replayed into the Flash client's own cookie jar, so dropping
            // HttpOnly entries here threw the login token away and the game bounced straight
            // back to the login page.
            Emit(new
            {
                href = uri.AbsoluteUri,
                cookies = cookies.Select(cookie =>
                    new { name = cookie.Name, value = cookie.Value }).ToArray()
            });
            Close();
        }
        catch (Exception error)
        {
            finished = false;
            Fail("cookie", "无法读取登录凭据：" + error.GetType().Name);
        }
    }

    private void Fail(string stage, string message)
    {
        if (finished) return;
        finished = true;
        watchdog.Stop();
        Emit(new { error = message, stage = stage });
        try
        {
            if (browser != null) browser.Visible = false;
            Text = "奥拉星 · 登录窗口异常";
            status.Text = message;
            status.Visible = true;
            status.BringToFront();
        }
        catch
        {
            // Window may already be closing.
        }
        closer = new System.Windows.Forms.Timer { Interval = 8000 };
        closer.Tick += delegate
        {
            closer.Stop();
            Close();
        };
        closer.Start();
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool SetProcessDPIAware();

    [STAThread]
    private static void Main()
    {
        // WebView2 rasterises into a surface sized from the process DPI awareness.
        // While the process is DPI-unaware the window gets bitmap-stretched by the desktop
        // compositor and that surface lands in the wrong place, which looks exactly like a
        // fully white window even though the page loaded and rendered without errors.
        try { SetProcessDPIAware(); }
        catch (EntryPointNotFoundException) { }
        bool created;
        using (Mutex guard = new Mutex(true, "AolaLoginWindow.SingleInstance", out created))
        {
            if (!created)
            {
                Emit(new { error = "另一个登录窗口正在使用，请先关闭它。", stage = "single-instance" });
                return;
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.Run(new LoginWindow());
        }
    }
}
