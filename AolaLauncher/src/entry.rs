use std::{error::Error, process::Command};

const PAGE: &str = "https://aola.100bt.com/play/play.html";

pub fn official_movie(log: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let curl = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("找不到 Windows 系统目录")?)
        .join("System32/curl.exe");
    let page = Command::new(curl)
        .args(["--disable", "--fail", "--silent", "--show-error", "--retry", "2", "--retry-all-errors", "--retry-max-time", "15", "--max-time", "12", PAGE])
        .output()?;
    if !page.status.success() {
        std::fs::write(log, format!("entry page fallback; curl exit {:?}\n",page.status.code()))?;
        eprintln!("入口页暂时不可用，尝试最近核实的官方 SWF。");
        return Ok("https://aola.100bt.com/play/start~2107300001.swf".into());
    }
    std::fs::write(log, "entry page fetched; resolving embedded movie\n")?;
    resolve_movie(&String::from_utf8_lossy(&page.stdout)).ok_or_else(|| "官方入口格式已变化，未找到游戏 SWF".into())
}

fn resolve_movie(page: &str) -> Option<String> {
    let movie = regex::Regex::new(r#"(?is)<object\b[^>]*\sdata\s*=\s*["'](start[\w.~-]*\.swf)["'][^>]*>"#).ok()?;
    Some(format!("https://aola.100bt.com/play/{}", movie.captures(page)?.get(1)?.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_versioned_entry_and_ignores_unrelated_movies() {
        assert_eq!(resolve_movie("<object data='version.txt'></object><object type='application/x-shockwave-flash' DATA = 'start~2107300001.swf'>").as_deref(), Some("https://aola.100bt.com/play/start~2107300001.swf"));
        assert_eq!(resolve_movie("<object data='https://example.com/start.swf'>"), None);
    }
}
