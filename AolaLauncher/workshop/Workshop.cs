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
            core.AddWebResourceRequestedFilter("https://workshop.invalid/*",CoreWebView2WebResourceContext.All);
            core.WebResourceRequested+=(s,e)=>{
                if(e.Request.Uri=="https://workshop.invalid/ort.wasm.min.js")e.Response=env.CreateWebResourceResponse(Resource("ort.wasm.min.js"),200,"OK","Content-Type: application/javascript\r\nCache-Control: no-store");
                else if(e.Request.Uri=="https://workshop.invalid/ort-wasm-simd.wasm")e.Response=env.CreateWebResourceResponse(Resource("ort-wasm-simd.wasm"),200,"OK","Content-Type: application/wasm\r\nCache-Control: no-store");
                else if(e.Request.Uri=="https://workshop.invalid/u2netp.onnx")e.Response=env.CreateWebResourceResponse(Resource("u2netp.onnx"),200,"OK","Content-Type: application/octet-stream\r\nCache-Control: no-store");
                else if(e.Request.Uri=="https://workshop.invalid/ort-license.txt")e.Response=env.CreateWebResourceResponse(Resource("ort-license.txt"),200,"OK","Content-Type: text/plain\r\nCache-Control: no-store");
                else if(e.Request.Uri=="https://workshop.invalid/u2net-license.txt")e.Response=env.CreateWebResourceResponse(Resource("u2net-license.txt"),200,"OK","Content-Type: text/plain\r\nCache-Control: no-store");
                else if(e.Request.Uri==Origin)e.Response=env.CreateWebResourceResponse(Resource("studio.html"),200,"OK","Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store");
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
    volatile bool rendering;
    volatile bool cancelRender;
    string blenderExe=@"D:\Blender\blender.exe";
    string PickModel(){
        using(var box=new OpenFileDialog()){
            box.Title="选择可信的本地模型或工程";
            box.Filter="Blender / MMD / 3D|*.pmd;*.blend;*.glb;*.fbx";
            return box.ShowDialog(this)==DialogResult.OK?box.FileName:null;
        }
    }
    string RenderFrames(string path,int frames,int size,int angle){
        string job=Path.Combine(Path.GetTempPath(),"XingqiBlender-"+Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(job);
        try{
            string script=Path.Combine(job,"render.py");
            using(var input=Resource("render.py"))
            using(var output=File.Create(script))input.CopyTo(output);
            var log=new StringBuilder();
            using(var proc=new System.Diagnostics.Process()){
                var start=proc.StartInfo;
                start.FileName=blenderExe;start.WorkingDirectory=job;
                start.UseShellExecute=false;start.CreateNoWindow=true;
                start.EnvironmentVariables["PYTHONUTF8"]="1";
                start.RedirectStandardOutput=start.RedirectStandardError=true;
                start.StandardOutputEncoding=start.StandardErrorEncoding=Encoding.UTF8;
                start.Arguments="-b --factory-startup --disable-autoexec -t 6 --python-exit-code 1 -P \""+script+"\" -- \""+path+"\" \""+job+"\" "+frames+" "+size+" "+angle;
                System.Diagnostics.DataReceivedEventHandler capture=(sender,e)=>{
                    if(e.Data==null)return;
                    lock(log){if(log.Length>4096)log.Clear();log.AppendLine(e.Data);}
                };
                proc.OutputDataReceived+=capture;proc.ErrorDataReceived+=capture;
                proc.Start();proc.BeginOutputReadLine();proc.BeginErrorReadLine();
                var timer=System.Diagnostics.Stopwatch.StartNew();
                while(!proc.WaitForExit(250)){
                    if(cancelRender||timer.Elapsed.TotalMinutes>15){
                        if(!proc.HasExited)proc.Kill();
                        proc.WaitForExit();
                        if(cancelRender)return "3D_CANCEL";
                        throw new TimeoutException("渲染超时，请减少面数或采样帧数。");
                    }
                }
                proc.WaitForExit();
                if(proc.ExitCode!=0||!log.ToString().Contains("WORKSHOP_OK"))
                    throw new InvalidDataException("Blender 未完成渲染。\n"+log.ToString());
            }
            using(var data=new MemoryStream()){
                using(var zip=new ZipArchive(data,ZipArchiveMode.Create,true)){
                    long limit=64L*1024*1024;
                    foreach(var file in Directory.GetFiles(job,"*.png")){
                        if((limit-=new FileInfo(file).Length)<0)throw new InvalidDataException("序列超过 64 MiB，请降低分辨率或帧数。");
                        var entry=zip.CreateEntry(Path.GetFileName(file),CompressionLevel.NoCompression);
                        using(var input=File.OpenRead(file))
                        using(var output=entry.Open())input.CopyTo(output);
                    }
                }
                return "3D_OK "+Convert.ToBase64String(Encoding.UTF8.GetBytes(Path.GetFileNameWithoutExtension(path)))+" "+Convert.ToBase64String(data.ToArray());
            }
        }finally{
            try{foreach(var file in Directory.GetFiles(job))File.Delete(file);Directory.Delete(job);}catch(IOException){}catch(UnauthorizedAccessException){}
        }
    }
    async Task<string> ImportModel(string text){
        var parts=text.Split(' ');int frames,size,angle;
        if(parts.Length!=4||!int.TryParse(parts[1],out frames)||!int.TryParse(parts[2],out size)||!int.TryParse(parts[3],out angle)
            ||frames<1||frames>48||size<256||size>1024||Math.Abs(angle)>45)throw new InvalidDataException("渲染参数无效");
        var model=PickModel();if(model==null)return "3D_CANCEL";
        if(!File.Exists(blenderExe)){
            using(var box=new OpenFileDialog()){
                box.Title="选择已安装的 Blender";box.Filter="Blender|blender.exe";
                if(box.ShowDialog(this)!=DialogResult.OK)return "3D_CANCEL";
                if(!Path.GetFileName(box.FileName).Equals("blender.exe",StringComparison.OrdinalIgnoreCase))throw new InvalidDataException("请选择 blender.exe");
                blenderExe=box.FileName;
            }
        }
        rendering=true;
        try{return await Task.Run(()=>RenderFrames(model,frames,size,angle));}
        finally{rendering=false;}
    }
    async void Receive(object sender, CoreWebView2WebMessageReceivedEventArgs args){
        if(args.Source!=Origin)return;
        string text;
        try{text=args.TryGetWebMessageAsString();}catch{return;}
        if(text=="3D_STOP"){if(rendering)cancelRender=true;return;}
        bool import=text.StartsWith("3D_START ",StringComparison.Ordinal);
        if(busy||(!import&&target==0))return;
        busy=true;cancelRender=false;
        string reply;
        try{
            if(import)reply=await ImportModel(text);
            else reply=await Task.Run(()=>Send(text));
        }catch(Exception ex){reply=(import?"3D_ERROR ":"ERR ")+ex.Message;}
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