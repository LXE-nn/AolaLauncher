mod insight;
mod entry;
mod recording;
use std::io::{BufRead, BufReader, Write};

use std::{env, error::Error, fs, path::PathBuf, process::{Command, ExitCode, Stdio}};

const LOGIN_PAGE: &str = "https://account.100bt.com/game/auth/login.html?gameName=aola&redirect=https%3A%2F%2Faola.100bt.com%2Fplay%2Fplay.html%3FwebLogin_src%3D%26webLogin_site%3D&action=login&platform=100bt&showReturn=false";

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let bin = env::current_exe()?.parent().ok_or("找不到程序目录")?.join("ruffle_desktop.exe");
    match args.as_slice() {
        [cmd, file, rest @ ..] if cmd == "replay" => {
            let selected = match rest {
                [] => None,
                [flag, n] if flag == "--frame" => Some(n.to_str().ok_or("序号格式错误")?.parse::<u64>()?),
                _ => return Err("用法：replay 文件 [--frame 序号]".into()),
            };
            let mut reader = BufReader::new(fs::File::open(file)?);
            loop {
                let buf = reader.fill_buf()?;
                if buf.is_empty() { return Err("回放文件为空".into()); }
                let spaces = buf.iter().take_while(|c| c.is_ascii_whitespace()).count();
                if spaces == 0 { break; }
                reader.consume(spaces);
            }
            if reader.fill_buf()?.first() == Some(&b'[') {
                if selected.is_some_and(|n| n != 1) { return Err("单快照仅有第 1 条".into()); }
                let data = serde_json::from_reader(reader)?;
                println!("{}", serde_json::to_string_pretty(&insight::snapshot(&data)?)?);
            } else {
                recording::replay(reader, selected, std::io::stdout().lock())?;
            }
        }
        [] => {
            let runs = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("缺少本地数据目录")?).join("AolaLauncherDev/Runs");
            fs::create_dir_all(&runs)?;
            let run = runs.join(format!("{}-{}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis(),std::process::id()));
            fs::create_dir(&run)?;
            let log = run.join("stages.log");
            let movie = entry::official_movie(&log)?;
            let curl = PathBuf::from(env::var_os("SystemRoot").ok_or("缺少系统目录")?).join("System32/curl.exe");
            let mut stages = fs::OpenOptions::new().append(true).open(&log)?;
            writeln!(stages,"downloading official entry SWF")?;
            let data = Command::new(curl).args(["--disable","--silent","--show-error","--fail","--max-time","12","--retry","4","--retry-all-errors","--retry-max-time","45","--proto","=https",&movie]).output()?;
            let cache = runs.join("start~2107300001.swf");
            let known = movie == "https://aola.100bt.com/play/start~2107300001.swf";
            let bytes = if !data.status.success() {
                let error = format!("官方 Flash 入口下载失败（curl {:?}）：{}",data.status.code(),String::from_utf8_lossy(&data.stderr));
                writeln!(stages,"{error}")?;
                let digest = "51cf285ad9800adce78da174191d1ecfb676669c8ce403c0cbef6b95a24e9d72";
                let certutil = PathBuf::from(env::var_os("SystemRoot").ok_or("缺少系统目录")?).join("System32/certutil.exe");
                if !known || !cache.is_file() {return Err(error.into());}
                let checked = Command::new(certutil).arg("-hashfile").arg(&cache).arg("SHA256").output()?;
                if !checked.status.success() || !String::from_utf8_lossy(&checked.stdout).lines().any(|l| l.trim().eq_ignore_ascii_case(digest)) {return Err(error.into());}
                writeln!(stages,"using verified cached official SWF for same URL")?;
                fs::read(&cache)?
            } else {
                if data.stdout.len()<8 || !matches!(&data.stdout[..3],b"FWS"|b"CWS"|b"ZWS") {return Err("官方入口返回的内容不是 SWF".into());}
                if known { let _ = fs::write(cache,&data.stdout); }
                data.stdout
            };
            let file = run.join("start.swf");
            fs::write(&file,bytes)?;
            writeln!(stages,"official entry SWF ready; starting Ruffle")?;
            let fresh_login = env::var_os("AOLA_DIAGNOSTIC_FRESH_LOGIN").is_some_and(|value| value == "1");
            let pending_session = if fresh_login {
                writeln!(stages, "opening isolated diagnostic web login")?;
                let mut login = Command::new(bin.with_file_name("aola-login.exe"));
                login.env("AOLA_LOGIN_TARGET", LOGIN_PAGE)
                    .env("AOLA_LOGIN_STAGE_LOG", &log)
                    .env("AOLA_LOGIN_PROFILE", run.join("WebProfile"));
                let result = login.output()?;
                if !result.status.success() || result.stdout.is_empty() {
                    writeln!(stages, "login window returned no session")?;
                    return Err("登录未完成：请重新双击启动器，并在登录窗口里完成登录".into());
                }
                Some(result.stdout)
            } else {
                writeln!(stages, "starting native game entry without a web session")?;
                None
            };
            // The game server lives behind a TCP socket. Ruffle defaults to SocketMode::Ask,
            // which pops a confirmation nobody clicks in a launcher, so the connection fails and
            // the game kicks the player out ("被吸出星球") and asks to reopen play.html.
            // The official client never prompts either, so allow it outright.
            let player_log = run.join("ruffle.log");
            let out = fs::OpenOptions::new().create(true).append(true).open(&player_log)?;
            let err = out.try_clone()?;
            let filter = if memory_probe_enabled() {
                "off,aola_transport=info,aola_battle=info,aola_attr_diag=info,aola_perf=info,aola_memory=debug,aola_mem_summary=info,ruffle_core::avm2=error"
            } else {
                "off,aola_transport=info,aola_battle=info,aola_attr_diag=info,aola_perf=info,aola_mem_summary=info,ruffle_core::avm2=error"
            };
            let filter = if env::var_os("AOLA_APPEARANCE_TRACE").is_some_and(|value| value == "1") {
                format!("{filter},aola_appearance=info")
            } else {
                filter.to_owned()
            };
            let mut player = Command::new(bin);
            configure_player(&mut player);
            player.env("AOLA_LOGIN_STAGE_LOG",&log).env("AOLA_START_URL",&movie)
                .env("AOLA_START_FILE",&file)
                .env_remove("AOLA_SESSION_STDIN")
                .env_remove("AOLA_SESSION_FILE")
                .env("RUST_LOG",filter)
                .arg("--tcp-connections").arg("allow")
                .arg("--dummy-external-interface").arg(movie)
                .stdout(Stdio::from(out)).stderr(Stdio::from(err));
            if let Some(session) = pending_session {
                let mut child = player.stdin(Stdio::piped()).env("AOLA_SESSION_STDIN", "1").spawn()?;
                child.stdin.take().ok_or("无法建立会话交接管道")?.write_all(&session)?;
            } else {
                player.spawn()?;
            }
        }
        [cmd, file] if cmd == "play" => {
            let path = PathBuf::from(file).canonicalize()?;
            let root = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("缺少本地数据目录")?);
            let run = root.join("AolaLauncherDev/Runs").join(format!(
                "offline-{}-{}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis(),
                std::process::id()
            ));
            fs::create_dir_all(&run)?;
            let log = fs::File::create(run.join("ruffle.log"))?;
            let mut player = Command::new(bin);
            configure_player(&mut player);
            player
                .env("AOLA_LOCAL_UI", "1")
                .env("AOLA_LOGIN_STAGE_LOG", run.join("stages.log"))
                .env("RUST_LOG", if memory_probe_enabled() {
                    "off,aola_battle=info,aola_memory=debug"
                } else {
                    "off,aola_battle=info"
                })
                .arg("--dummy-external-interface").arg(path)
                .stdout(log.try_clone()?).stderr(log)
                .spawn()?;
        }
        _ => return Err("用法：aola-launcher [play 本地.swf | replay 战斗快照.json]".into()),
    }
    Ok(())
}

fn memory_probe_enabled() -> bool {
    env::var_os("AOLA_MEMORY_PROBE").is_some_and(|value| value == "1")
}

fn configure_player(player: &mut Command) {
    if cfg!(windows) && env::var_os("MIMALLOC_PURGE_DELAY").is_none() {
        player.env("MIMALLOC_PURGE_DELAY", "0");
    }
    for (key, value) in [
        ("AOLA_GC_EARLIER", "1"),
        ("AOLA_IDLE_TEXTURE_EXPIRY", "1"),
        ("AOLA_DISPLAY_CACHE", "1"),
    ] {
        if env::var_os(key).is_none() {
            player.env(key, value);
        }
    }
    if memory_probe_enabled() {
        if let Some(backend) = env::var("AOLA_DIAGNOSTIC_GRAPHICS").ok()
            .filter(|backend| matches!(backend.as_str(), "dx12" | "vulkan" | "gl"))
        {
            player.args(["--graphics", backend.as_str()]);
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { eprintln!("{e}"); if env::args_os().len()==1 {
            eprintln!("请检查网络，按回车关闭后重新双击启动器重试。");
            let _=std::io::stdin().read_line(&mut String::new());
        } ExitCode::FAILURE }
    }
}
