using System;
using System.IO;
using System.Drawing;
using System.Windows.Forms;
using System.Runtime.InteropServices;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

sealed class Cutin : Form {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int L,T,R,B; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h,out Rect r);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h,ref Point p);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    readonly WebView2 web=new WebView2{Dock=DockStyle.Fill};
    readonly Timer clock=new Timer{Interval=90};
    readonly IntPtr game;
    DateTime deadline=DateTime.UtcNow.AddSeconds(6);
    bool started;
    protected override bool ShowWithoutActivation {get{return true;}}
    public static void Run(string handle){
        long id;if(!long.TryParse(handle,out id))return;
        SetProcessDPIAware();
        Application.EnableVisualStyles();
        Application.Run(new Cutin(new IntPtr(id)));
    }
    Cutin(IntPtr h){
        game=h;FormBorderStyle=FormBorderStyle.None;
        StartPosition=FormStartPosition.Manual;ShowInTaskbar=false;Opacity=0;BackColor=Color.Black;
        Controls.Add(web);
        KeyPreview=true;KeyDown+=(s,e)=>{if(e.KeyCode==Keys.Escape)Close();};
        clock.Tick+=(s,e)=>Follow();
        Shown+=Start;
        FormClosed+=(s,e)=>clock.Dispose();
    }
    bool Follow(){
        Rect r;Point p=new Point();
        var focus=GetForegroundWindow();
        if(!GetClientRect(game,out r)||!ClientToScreen(game,ref p)||IsIconic(game)||DateTime.UtcNow>deadline||
          (focus!=game && focus!=Handle)){Close();return false;}
        Bounds=new Rectangle(p.X,p.Y,r.R,r.B);return true;
    }
    async void Start(object sender,EventArgs args){
        try{
            if(!Follow())return;
            clock.Start();
            var bytes=new MemoryStream();
            using(var src=Console.OpenStandardInput()){
                var buf=new byte[65536];int n;
                while((n=src.Read(buf,0,buf.Length))>0){
                    if(bytes.Length+n>16777216){Close();return;}
                    bytes.Write(buf,0,n);
                }
            }
            var data=bytes.ToArray();
            if(data.Length<12){Close();return;}
            var mime=data[0]==26?"video/webm":"video/mp4";
            var profile=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Xingqi","Cutin");
            var env=await CoreWebView2Environment.CreateAsync(null,profile,new CoreWebView2EnvironmentOptions("--autoplay-policy=no-user-gesture-required"));
            if(IsDisposed)return;
            await web.EnsureCoreWebView2Async(env);
            if(IsDisposed)return;
            var c=web.CoreWebView2;
            c.Settings.AreDefaultContextMenusEnabled=false;c.Settings.AreDevToolsEnabled=false;
            c.Settings.IsStatusBarEnabled=false;c.Settings.AreHostObjectsAllowed=false;
            c.AddWebResourceRequestedFilter("https://cutin.invalid/*",CoreWebView2WebResourceContext.All);
            c.WebResourceRequested+=(s,e)=>{
                if(e.Request.Uri=="https://cutin.invalid/v"){
                    e.Response=env.CreateWebResourceResponse(new MemoryStream(data),200,"OK","Content-Type: "+mime+"\r\nCache-Control: no-store");
                }else{
                    string html=@"<!doctype html><meta charset=utf-8><style>body{margin:0;background:black}video{width:100vw;height:100vh;object-fit:contain}button{position:fixed;right:3%;top:4%;border:1px solid #fff8;color:white;background:#102130a0;border-radius:24px;font:16px sans-serif;padding:9px 21px;cursor:pointer}</style>
                    <video id=v playsinline></video><button onclick='done()'>跳过　››</button><script>
                    const done=()=>chrome.webview.postMessage('end');
                    v.onended=v.onerror=done;v.onplaying=()=>chrome.webview.postMessage('play');
                    onkeydown=e=>{if(e.key==='Escape')done()};
                    fetch('/v').then(r=>r.blob()).then(b=>{v.src=URL.createObjectURL(b);return v.play()}).catch(done)</script>";
                    e.Response=env.CreateWebResourceResponse(new MemoryStream(System.Text.Encoding.UTF8.GetBytes(html)),200,"OK","Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store");
                }
            };
            c.WebMessageReceived+=(s,e)=>{
                if(e.TryGetWebMessageAsString()=="play"){
                    if(!started && Follow()){started=true;deadline=DateTime.UtcNow.AddSeconds(60);Opacity=1;Activate();web.Focus();}
                }else BeginInvoke(new Action(Close));
            };
            c.Navigate("https://cutin.invalid/");
        }catch{if(!IsDisposed)Close();}
    }
}