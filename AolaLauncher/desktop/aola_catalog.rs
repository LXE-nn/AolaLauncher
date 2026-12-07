use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE: &str = "https://aola.100bt.com/h5/";
const CACHE: &str = "official-mod-catalog-v1.json";

#[derive(Default)]
pub(super) struct Catalog {
    pub forms: BTreeMap<String, String>,
    pub skins: BTreeMap<String, String>,
    pub posters: BTreeMap<String, String>,
    pub poster_versions: BTreeMap<String, String>,
    version: String,
}

fn fetch(path: &str, max_bytes: &str) -> Result<Vec<u8>> {
    let mut command = Command::new("curl.exe");
    command.args([
        "--fail", "--silent", "--show-error", "--connect-timeout", "8", "--max-time", "40",
        "--compressed", "--max-filesize", max_bytes, &format!("{BASE}{path}"),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().context("启动官方静态资源下载")?;
    ensure!(output.status.success(), "下载 {path} 失败（{}）", output.status);
    Ok(output.stdout)
}

fn versioned(path: &str, version: &str) -> Option<String> {
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (stem, ext) = path.rsplit_once('.')?;
    Some(format!("{stem}~{version}.{ext}"))
}

fn resource_version(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.as_u64()?.to_string()),
        _ => None,
    }
}

fn download(path: &str, versions: &Value, limit: &str) -> Result<Vec<u8>> {
    let version = resource_version(&versions[path]).with_context(|| format!("官方清单缺少 {path} 的资源版本"))?;
    fetch(&versioned(path, &version).context("官方资源版本格式异常")?, limit)
}

pub(super) fn poster_url(id: &str, version: &str) -> Option<String> {
    let path = format!("pet/petskin/background/bg/img_petskinbackground_{id}.png");
    Some(format!("{BASE}{}", versioned(&path, version)?))
}

fn id(value: &Value) -> Option<u32> {
    value.as_str()?.parse().ok()
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn parse_dictionary(raw: &[u8], catalog: &mut Catalog) -> Result<u32> {
    let source: Value = serde_json::from_slice(raw)?;
    let rows = source["data"].as_object().context("图鉴缺少 data 表")?;
    let mut highest = 0;
    for (key, row) in rows {
        let entry_id = id(&row[0]).context("图鉴编号无效")?;
        ensure!(entry_id > 0 && key.parse() == Ok(entry_id), "图鉴编号不匹配");
        let Some(name) = text(&row[1]) else { continue; };
        // PetDictionaryDataItem.isPetSkin reads column 18. Column 0 is the
        // actual pet asset ID. Column 18 is a class label, not an asset ID.
        let label = row[18].as_str().and_then(|s| s.parse::<i32>().ok())
            .context("图鉴皮肤分类缺失")?;
        let entries = if label >= 0 { &mut catalog.skins } else { &mut catalog.forms };
        entries.insert(key.clone(), name.to_owned());
        highest = highest.max(entry_id);
    }
    Ok(highest)
}

/// Parse a literal array element or constructor argument without evaluating JS.
/// Commas in strings, nested arrays, calls and objects are part of the value.
fn expression_end(input: &str, delimiters: &[u8]) -> Result<usize> {
    let mut closer = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    for (index, byte) in input.bytes().enumerate() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            continue;
        }
        if closer.is_empty() && delimiters.contains(&byte) {
            return Ok(index);
        }
        match byte {
            b'"' | b'\'' | 96 => quote = Some(byte),
            b'[' => closer.push(b']'),
            b'(' => closer.push(b')'),
            b'{' => closer.push(b'}'),
            b']' | b')' | b'}' => ensure!(closer.pop() == Some(byte), "配置括号不匹配"),
            _ => {}
        }
    }
    bail!("配置记录未结束")
}

fn read_string(arg: &str) -> Result<String> {
    Ok(serde_json::from_str(arg.trim()).context("官方名称格式无效")?)
}

fn optional_name(suffix: &str, method: &str) -> Result<Option<String>> {
    suffix.split_once(method).map(|(_, value)| {
        let end = expression_end(value, b")")?;
        read_string(&value[..end])
    }).transpose()
}

fn parse_skin_config(script: &str, catalog: &mut Catalog) -> Result<HashSet<String>> {
    let (_, opening) = script.split_once("PetSkinConfig.DATAS = [")
        .context("官方脚本缺少 PetSkinConfig.DATAS")?;
    // The generated table is one constructor per line, with a dedicated closing line.
    let table = opening.lines().take_while(|line| line.trim() != "];");
    let (_, offset) = script.split_once("PetSkinInfo.EXT_ID = ").context("缺少双海报编号偏移")?;
    let offset: u32 = offset.split(';').next().unwrap_or_default().trim().parse()?;
    let mut poster_only = HashSet::new();
    let mut count = 0;
    for line in table {
        let line = line.trim();
        if !line.starts_with("new _PetSkinInfo__WEBPACK_IMPORTED_MODULE_") {
            continue;
        }
        let (_, constructor) = line.split_once("[\"default\"](").context("皮肤构造器变更")?;
        let end = expression_end(constructor, b")")?;
        let suffix = &constructor[end + 1..];
        let mut rest = &constructor[..=end];
        let mut args = Vec::new();
        loop {
            let comma = expression_end(rest, b",)")?;
            args.push(rest[..comma].trim());
            if rest.as_bytes()[comma] == b')' {
                break;
            }
            rest = &rest[comma + 1..];
        }
        ensure!(args.len() >= 4, "皮肤配置缺少必需参数");
        let bg_id: u32 = args[0].parse()?;
        let name = read_string(args[1]).with_context(|| format!("皮肤配置行 {bg_id}"))?;
        let skin_id: u32 = args[3].parse()?;
        let flag = |index: usize| match args.get(index).copied() {
            None | Some("false" | "undefined") => Ok(false),
            Some("true") => Ok(true),
            _ => bail!("皮肤配置布尔参数变更"),
        };
        let has_background = flag(4)?;
        let show_pet = flag(5)?;
        let normal_pet = flag(9)?;
        let skin_key = skin_id.to_string();
        if has_background {
            let poster_name = optional_name(suffix, ".setHaiBaoName(")?.unwrap_or_else(|| name.clone());
            catalog.posters.insert(bg_id.to_string(), poster_name);
            if suffix.contains(".setMultiHaiBao()") {
                let alternate = bg_id.checked_add(offset).context("海报编号溢出")?;
                let alternate_name =
                    optional_name(suffix, ".setNextHaiBaoName(")?.unwrap_or_else(|| name.clone());
                catalog.posters.insert(alternate.to_string(), alternate_name);
            }
        }
        if has_background && !show_pet && !normal_pet {
            // Some extended configurations are reward/scene handles only.
            poster_only.insert(skin_key);
        } else if !normal_pet && skin_id > 0 {
            catalog.skins.entry(skin_key).or_insert(name);
        }
        count += 1;
    }
    ensure!(count > 0, "官方皮肤配置为空");
    for key in &poster_only {
        catalog.skins.remove(key);
    }
    Ok(poster_only)
}

fn fill_serial_forms(
    source: &str, highest: u32, poster_only: &HashSet<String>, catalog: &mut Catalog,
) -> Result<()> {
    let (_, after) = source.split_once("\"pmDataMap\"").context("缺少 pmDataMap")?;
    let mut rows = after.trim_start().strip_prefix(':').context("pmDataMap 分隔符无效")?
        .trim_start().strip_prefix('{').context("pmDataMap 类型无效")?;
    loop {
        rows = rows.trim_start();
        if rows.starts_with('}') { break; }
        let colon = expression_end(rows, b":")?;
        let key = read_string(&rows[..colon])?;
        let row_start = rows[colon + 1..].trim_start();
        let end = expression_end(row_start, b",}")?;
        let number: u32 = key.parse()?;
        if (1..=highest).contains(&number) && !poster_only.contains(&key)
            && !catalog.skins.contains_key(&key) && !catalog.forms.contains_key(&key)
        {
            let row: Value = serde_json::from_str(&row_start[..end])?;
            ensure!(id(&row[0]) == Some(number), "亚比配置编号不匹配");
            if let Some(name) = text(&row[1]) {
                catalog.forms.insert(key, name.to_owned());
            }
        }
        if row_start.as_bytes()[end] == b'}' { break; }
        rows = &row_start[end + 1..];
    }
    catalog.forms.retain(|key, _| !catalog.skins.contains_key(key) && !poster_only.contains(key));
    Ok(())
}

fn restore_cached(bytes: &[u8]) -> Result<Catalog> {
    let v: Value = serde_json::from_slice(bytes)?;
    let catalog = Catalog {
        forms: serde_json::from_value(v["forms"].clone())?,
        skins: serde_json::from_value(v["skins"].clone())?,
        posters: serde_json::from_value(v["posters"].clone())?,
        poster_versions: serde_json::from_value(v["poster_versions"].clone())?,
        version: v["version"].as_str().context("缓存没有版本")?.to_owned(),
    };
    check_complete(&catalog)?;
    Ok(catalog)
}

fn check_complete(catalog: &Catalog) -> Result<()> {
    ensure!(catalog.forms.len() >= 5_000 && catalog.skins.len() >= 500
        && catalog.posters.len() >= 100, "官方目录数量异常，形态 {}、皮肤 {}、海报 {}", catalog.forms.len(), catalog.skins.len(), catalog.posters.len());
    Ok(())
}

fn refresh(cached: Option<&Catalog>) -> Result<Option<Catalog>> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let start: Value = serde_json::from_slice(&fetch(&format!("start~{timestamp}.json"), "1048576")?)?;
    let version = start["version"].as_str().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .context("官方入口没有有效版本")?;
    if cached.is_some_and(|c| c.version == version) { return Ok(None); }
    let mut manifest: Value = serde_json::from_slice(&fetch(&format!("version~{version}.json"), "33554432")?)?;
    for (key, value) in start["files"].as_object().into_iter().flatten() {
        manifest[key] = value.clone();
    }

    let mut catalog = Catalog { version: version.to_owned(), ..Catalog::default() };
    let highest = parse_dictionary(&download("data/petdictionarydata.json", &manifest, "8388608")?, &mut catalog)?;
    let script = download("js/gamemain.js", &manifest, "50331648")?;
    let poster_only = parse_skin_config(std::str::from_utf8(&script)?, &mut catalog)?;
    drop(script);
    let pm = download("data/pmdatalist.json", &manifest, "50331648")?;
    fill_serial_forms(std::str::from_utf8(&pm)?, highest, &poster_only, &mut catalog)?;
    drop(pm);
    for poster_id in catalog.posters.keys() {
        let path = format!("pet/petskin/background/bg/img_petskinbackground_{poster_id}.png");
        if let Some(value) = resource_version(&manifest[&path]) {
            catalog.poster_versions.insert(poster_id.clone(), value.to_owned());
        }
    }
    check_complete(&catalog)?;
    Ok(Some(catalog))
}

pub(super) fn load() -> Result<(Catalog, bool)> {
    let cached = ruffle_core::aola_h5_pet::disk_cache_get(CACHE)
        .and_then(|data| restore_cached(&data).ok());
    match refresh(cached.as_ref()) {
        Ok(Some(catalog)) => {
            let data = serde_json::to_vec(&serde_json::json!({
                "forms": catalog.forms, "skins": catalog.skins, "posters": catalog.posters,
                "poster_versions": catalog.poster_versions, "version": catalog.version,
            }))?;
            ruffle_core::aola_h5_pet::disk_cache_put(CACHE, &data);
            Ok((catalog, false))
        }
        Ok(None) => Ok((cached.context("目录缓存缺失")?, false)),
        Err(error) => {
            tracing::warn!("官方形象目录刷新失败: {error:#}");
            match cached {
                Some(catalog) => Ok((catalog, true)),
                None => Err(error),
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_and_config_use_distinct_resource_ids() {
        let row = |id: &'static str, name: &'static str, label: &'static str| {
            let mut columns = vec![""; 19];
            columns[0] = id;
            columns[1] = name;
            columns[18] = label;
            columns
        };
        let mut catalog = Catalog::default();
        let dictionary = serde_json::to_vec(&serde_json::json!({"data": {
            "1": row("1", "兔小子", "-1"),
            "6128": row("6128", "温情疗怀-虚空龙灵", "4"),
            "800": row("800", "正式亚比", "-1")
        }})).unwrap();
        let highest = parse_dictionary(&dictionary, &mut catalog).unwrap();
        let source = r#"
PetSkinConfig.DATAS = [
    new _PetSkinInfo__WEBPACK_IMPORTED_MODULE_0__["default"](10, "假日, 潜", Type.A, 3528, false, true),
    new _PetSkinInfo__WEBPACK_IMPORTED_MODULE_0__["default"](4, "服装编号不是海报", Type.A, 3735, true, false, false, [3528]).setHaiBaoName("组合海报"),
    new _PetSkinInfo__WEBPACK_IMPORTED_MODULE_0__["default"](745, "初始海报", Type.A, 800, true, true, false, null, "", true).setMultiHaiBao().setNextHaiBaoName("第二海报"),
];
PetSkinInfo.EXT_ID = 10000;"#;
        let excluded = parse_skin_config(source, &mut catalog).unwrap();
        fill_serial_forms(r#"{"pmDataMap": {"2": ["2","犀利兔"],"3528":["3528","皮肤"],
             "3735":["3735","仅海报"],"6128":["6128","皮肤"],"9000":["9000","非图鉴序列"]}}"#,
            highest, &excluded, &mut catalog).unwrap();
        assert_eq!(catalog.forms["2"], "犀利兔");
        assert!(catalog.forms.contains_key("800"));
        assert!(!catalog.forms.contains_key("6128"));
        assert!(!catalog.forms.contains_key("3735"));
        assert!(!catalog.forms.contains_key("9000"));
        assert!(catalog.skins.contains_key("3528"));
        assert!(!catalog.skins.contains_key("10"));
        assert!(!catalog.skins.contains_key("800"));
        assert_eq!(catalog.posters["4"], "组合海报");
        assert_eq!(catalog.posters["10745"], "第二海报");
        assert!(!catalog.posters.contains_key("3735"));
    }

    #[test]
    #[ignore = "需要访问官方的公开静态资源"]
    fn live_official_catalog() {
        let catalog = refresh(None).unwrap().unwrap();
        println!("version={} forms={} skins={} posters={} versioned_posters={}",
            catalog.version, catalog.forms.len(), catalog.skins.len(), catalog.posters.len(),
            catalog.poster_versions.len());
        assert_eq!(catalog.forms["1"], "兔小子");
        assert!(!catalog.forms.contains_key("6128"));
        assert!(catalog.skins.contains_key("6128"));
        assert!(!catalog.skins.contains_key("668"));
        assert_eq!(catalog.posters["4"], "樱花の恋舞");
    }
}
