using System;
using System.IO;
using System.Drawing;
using System.Text;
using System.IO.Compression;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

sealed class Workshop : Form {
    const string Origin = "https://workshop.invalid/index.html";
    readonly WebView2 web = new WebView2 { Dock=DockStyle.Fill };
    readonly uint target;
    readonly string home = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"Xingqi","Workshop");
    bool busy;
    Workshop(uint id) {
        target=id;
        Text="星启 · 改模工坊" + (id==0 ? "  |  仅制作" : "  |  目标亚比 #"+id);
        BackColor=Color.FromArgb(11,16,24);
        StartPosition=FormStartPosition.CenterScreen;
        var bounds=Screen.FromPoint(Cursor.Position).WorkingArea;
        Size=new Size(Math.Min(1400,bounds.Width), Math.Min(900,bounds.Height));
        MinimumSize=new Size(850,590);
        Controls.Add(web);
        Shown+=Init;
        FormClosing+=(s,e)=>{if(busy && e.CloseReason==CloseReason.UserClosing)e.Cancel=true;};
    }
    static Stream Resource(string name){return typeof(Workshop).Assembly.GetManifestResourceStream(name);}
    async void Init(object sender, EventArgs args) {
        try {
            var env=await CoreWebView2Environment.CreateAsync(null,Path.Combine(home,"WebView"));
            await web.EnsureCoreWebView2Async(env);
            var core=web.CoreWebView2;
            core.Settings.AreHostObjectsAllowed=false;
            core.Settings.AreDevToolsEnabled=false;
            core.Settings.IsStatusBarEnabled=false;
            core.NavigationStarting+=(s,e)=>{e.Cancel=e.Uri!=Origin;};
            core.NewWindowRequested+=(s,e)=>{e.Handled=true;};
            core.AddWebResourceRequestedFilter(Origin,CoreWebView2WebResourceContext.Document);
            core.WebResourceRequested+=(s,e)=>{
                if(e.Request.Uri==Origin)e.Response=env.CreateWebResourceResponse(Resource("studio.html"),200,"OK","Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store");
            };
            core.WebMessageReceived+=Receive;
            using(var reader=new StreamReader(Resource("bridge.js"))){
                await core.AddScriptToExecuteOnDocumentCreatedAsync(reader.ReadToEnd().Replace("__TARGET__",target.ToString()));
            }
            core.Navigate(Origin);
        } catch(Exception ex){
            MessageBox.Show("工坊启动失败，请检查 WebView2。\n"+ex.Message,Text);
            Environment.ExitCode=1; Close();
        }
    }
    internal static void Extract(byte[] data,string root) {
        using(var archive=new ZipArchive(new MemoryStream(data),ZipArchiveMode.Read)){
            if(archive.Entries.Count>128 || archive.GetEntry("manifest.json")==null)throw new InvalidDataException("资源清单无效");
            long remaining=64L*1024*1024;
            foreach(var item in archive.Entries){
                string ext=Path.GetExtension(item.FullName).ToLowerInvariant();
                if(ext!=".mp4" && ext!=".webm" && ext!=".json" && ext!=".png" && ext!=".atlas" && !item.FullName.EndsWith(".atlas.txt",StringComparison.OrdinalIgnoreCase))throw new InvalidDataException("文件类型无效");
                foreach(string part in item.FullName.Split('/')){
                    if(part.Length==0 || part.EndsWith(".") || part.EndsWith(" ") || part.IndexOfAny(Path.GetInvalidFileNameChars())>=0 ||
                       System.Text.RegularExpressions.Regex.IsMatch(part,@"^(con|prn|aux|nul|com\d|lpt\d)(\.|$)",System.Text.RegularExpressions.RegexOptions.IgnoreCase))
                        throw new InvalidDataException("文件名无效");
                }
                if(item.Length>remaining||item.Length>16*1024*1024)throw new InvalidDataException("资源过大");
                var path=Path.Combine(root,item.FullName);
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                using(var dst=new FileStream(path,FileMode.CreateNew,FileAccess.Write))
                using(var src=item.Open()){
                    byte[] block=new byte[65536]; int n;
                    while((n=src.Read(block,0,block.Length))>0){
                        if((remaining-=n)<0 || dst.Length+n>item.Length)throw new InvalidDataException("资源长度异常");
                        dst.Write(block,0,n);
                    }
                    if(dst.Length!=item.Length)throw new InvalidDataException("文件不完整");
                }
            }
        }
    }
    readonly StreamReader channelIn=new StreamReader(Console.OpenStandardInput(),Encoding.UTF8);
    readonly StreamWriter channelOut=new StreamWriter(Console.OpenStandardOutput(),new UTF8Encoding(false)){AutoFlush=true};
    string Send(string text){
        if(text.Length>92000000)throw new InvalidDataException("资源过大");
        var token=Guid.NewGuid().ToString("N");
        string root=Path.Combine(home,"Packs",token);
        Extract(Convert.FromBase64String(text),root);
        channelOut.WriteLine(token);
        var reply=channelIn.ReadLine();
        if(reply==null)throw new IOException("游戏连接已断开，请导出资源包。");
        return reply;
    }
    async void Receive(object sender, CoreWebView2WebMessageReceivedEventArgs args){
        if(busy||target==0||args.Source!=Origin)return;
        busy=true;
        string reply;
        try{
            var text=args.TryGetWebMessageAsString();
            reply=await Task.Run(()=>Send(text));
        }catch(Exception ex){reply="ERR "+ex.Message;}
        busy=false;
        if(!IsDisposed && web.CoreWebView2!=null)web.CoreWebView2.PostWebMessageAsString(reply);
    }
    [STAThread] static void Main(string[] args){
        if(args.Length==2 && args[0]=="--cutin"){Cutin.Run(args[1]);return;}
        uint id=0;
        if(args.Length==1)uint.TryParse(args[0],out id);
        Application.EnableVisualStyles();
        Application.Run(new Workshop(id));
    }
}