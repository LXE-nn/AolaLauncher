//! Import adapter for local appearance packs only. Never mutate source assets.
use serde_json::{Value, json};
type Result<T> = std::result::Result<T, String>;

fn cubic(a: f64, b: f64, c: f64, d: f64, t: f64) -> f64 {
    let s = 1. - t;
    s * s * s * a + 3. * s * s * t * b + 3. * s * t * t * c + t * t * t * d
}

fn number(v: &Value, default: f64) -> Result<f64> {
    if v.is_null() {
        return Ok(default);
    }
    v.as_f64()
        .filter(|x| x.abs() <= 1e7)
        .ok_or_else(|| "Spine 关键帧数值无效".into())
}

// Spine 4 control points live in time/value space, independently per channel.
fn sample(keys: &[Value], t: f64, field: &str, axis: usize, default: f64) -> Result<f64> {
    let i = keys.partition_point(|k| k["time"].as_f64().unwrap_or(0.) <= t);
    if i == 0 {
        return Ok(default);
    }
    let a = &keys[i - 1];
    let value = |k: &Value| {
        number(
            if field == "angle" && k["angle"].is_null() {
                &k["value"]
            } else {
                &k[field]
            },
            default,
        )
    };
    let x = number(&a["time"], 0.)?;
    let y = value(a)?;
    if i == keys.len() || t == x || a["curve"] == "stepped" {
        return Ok(y);
    }
    let b = &keys[i];
    let end = number(&b["time"], 0.)?;
    let dest = value(b)?;
    let Some(c) = a["curve"].as_array() else {
        return Ok(y + (dest - y) * ((t - x) / (end - x)));
    };
    let j = 4 * axis;
    let p = c.get(j..j + 4).ok_or("Spine 曲线缺少通道")?;
    let [x1, y1, x2, y2] = [
        number(&p[0], x)?,
        number(&p[1], y)?,
        number(&p[2], end)?,
        number(&p[3], dest)?,
    ];
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..24 {
        let u = (lo + hi) / 2.;
        if cubic(x, x1, x2, end, u) < t {
            lo = u
        } else {
            hi = u
        }
    }
    Ok(cubic(y, y1, y2, dest, (lo + hi) / 2.))
}

fn track(b: &mut Value, kind: &str, left: &str, right: &str, budget: &mut usize) -> Result<()> {
    let split = b.get(left).is_some() || b.get(right).is_some();
    let main = b[kind].as_array().map(Vec::as_slice).unwrap_or_default();
    if split && !main.is_empty() {
        return Err(format!("{kind} 包含冲突的分轴动画"));
    }
    let x = if split {
        b[left].as_array().map(Vec::as_slice).unwrap_or_default()
    } else {
        main
    };
    let y = if split {
        b[right].as_array().map(Vec::as_slice).unwrap_or_default()
    } else {
        &[]
    };
    if x.is_empty() && y.is_empty() {
        return Ok(());
    }
    let rotate = kind == "rotate";
    let default = if kind == "scale" { 1. } else { 0. };
    let mut times = Vec::new();
    let mut bake = split;
    for keys in [x, y] {
        let mut prev = -1.;
        for (i, k) in keys.iter().enumerate() {
            let t = number(&k["time"], 0.)?;
            if !k.is_object() || t < 0. || t < prev {
                return Err(format!("{kind} 关键帧时间无效"));
            }
            prev = t;
            times.push(t);
            let mut n = 1;
            if let Some(c) = k["curve"].as_array() {
                if c.len() != if rotate || split { 4 } else { 8 }
                    || c.iter().any(|p| !p.is_number())
                {
                    return Err(format!("{kind} 曲线通道无效"));
                }
                bake = true;
            }
            if rotate {
                let angle = |v: &Value| number(v.get("angle").unwrap_or(&v["value"]), 0.);
                let a = angle(k)?;
                if let Some(next) = keys.get(i + 1) {
                    if k["curve"] != "stepped" {
                        n = ((angle(next)? - a).abs() / 150.).ceil() as usize;
                    }
                }
                if n > 1 || k.get("angle").is_none() && k.get("value").is_some() {
                    bake = true
                }
            }
            if let Some(next) = keys.get(i + 1) {
                let end = number(&next["time"], 0.)?;
                if k["curve"].is_array() {
                    n = n.max(((end - t) * 60.).ceil() as usize)
                }
                if split && k["curve"] == "stepped" && end > t {
                    times.push((end - 0.00001).max(t))
                }
                if n > *budget {
                    return Err("Spine 曲线采样超过安全上限".into());
                }
                for j in 1..n {
                    times.push(t + (end - t) * j as f64 / n as f64)
                }
            }
            if times.len() > 60000 {
                return Err("Spine 单轨过长".into());
            }
        }
    }
    if !bake {
        return Ok(());
    }
    times.sort_by(f64::total_cmp);
    times.dedup();
    *budget = budget
        .checked_sub(times.len())
        .ok_or("Spine 曲线采样超过安全上限")?;
    let mut out = Vec::new();
    for t in times {
        let mut f = if rotate {
            json!({"angle":sample(x,t,"angle",0,0.)?})
        } else if split {
            json!({"x":sample(x,t,"value",0,default)?,"y":sample(y,t,"value",0,default)?})
        } else {
            json!({"x":sample(x,t,"x",0,default)?,"y":sample(x,t,"y",1,default)?})
        };
        f["time"] = json!(t);
        for field in f.as_object_mut().unwrap().values_mut() {
            if let Some(v) = field.as_f64() {
                *field = json!((v * 1e7).round() / 1e7)
            }
        }
        if !split {
            let i = x.partition_point(|k| k["time"].as_f64().unwrap_or(0.) <= t);
            if i > 0 && x[i - 1]["curve"] == "stepped" {
                f["curve"] = json!("stepped")
            }
        }
        out.push(f)
    }
    b[kind] = Value::Array(out);
    if split {
        if let Some(o) = b.as_object_mut() {
            o.remove(left);
            o.remove(right);
        }
    }
    Ok(())
}
// Never let absolute control points enter the legacy normalized sampler.
fn linearize_extra(v: &mut Value) {
    match v {
        Value::Object(map) => {
            if map.get("curve").is_some_and(Value::is_array) {
                map.remove("curve");
            }
            for child in map.values_mut() {
                linearize_extra(child)
            }
        }
        Value::Array(a) => {
            for child in a {
                linearize_extra(child)
            }
        }
        _ => {}
    }
}
fn alias(v: &mut Value, from: &str, to: &str) {
    if v.get(to).is_none() && v.get(from).is_some() {
        v[to] = v[from].take()
    }
}
pub(super) fn adapt(bytes: Vec<u8>) -> Result<Vec<u8>> {
    let mut j: Value =
        serde_json::from_slice(&bytes).map_err(|_| "需要 Spine JSON，二进制请先转换")?;
    let version = j["skeleton"]["spine"].as_str().unwrap_or("");
    if version.is_empty() || version.starts_with("3.") {
        return Ok(bytes);
    }
    let mut parts = version.split('.');
    if parts.next() != Some("4") || !matches!(parts.next(), Some("0" | "1" | "2")) {
        return Err(format!(
            "尚未验证的 Spine 版本 {version}，请导出 3.8 或 4.0–4.2 JSON"
        ));
    }
    if j["physics"].as_array().is_some_and(|a| !a.is_empty()) {
        tracing::warn!("自定义改模仅播放关键帧，不模拟 Spine 物理约束");
    }
    for k in ["transform", "path", "bones"] {
        if let Some(items) = j.get_mut(k).and_then(Value::as_array_mut) {
            for v in items {
                if k == "bones" {
                    alias(v, "inherit", "transform");
                    continue;
                }
                for (src, dst) in [
                    ("mixRotate", "rotateMix"),
                    ("mixX", "translateMix"),
                    ("mixScaleX", "scaleMix"),
                    ("mixShearY", "shearMix"),
                ] {
                    alias(v, src, dst)
                }
            }
        }
    }
    let mut budget = 60000;
    if let Some(anims) = j.get_mut("animations").and_then(Value::as_object_mut) {
        for anim in anims.values_mut() {
            if let Some(bones) = anim.get_mut("bones").and_then(Value::as_object_mut) {
                for b in bones.values_mut() {
                    for (name, x, y) in [
                        ("translate", "translatex", "translatey"),
                        ("scale", "scalex", "scaley"),
                        ("shear", "shearx", "sheary"),
                        ("rotate", "rotatex", "rotatey"),
                    ] {
                        track(b, name, x, y, &mut budget)?;
                    }
                }
            }
            if let Some(slots) = anim.get_mut("slots").and_then(Value::as_object_mut) {
                for s in slots.values_mut() {
                    alias(s, "rgba", "color");
                }
            }
            for kind in ["slots", "ik", "paths", "deform", "transform"] {
                if let Some(v) = anim.get_mut(kind) {
                    linearize_extra(v)
                }
            }
        }
    }
    let out = serde_json::to_vec(&j).map_err(|e| e.to_string())?;
    if out.len() > 12 * 1024 * 1024 {
        return Err("Spine 转换后数据过大".into());
    }
    Ok(out)
}
