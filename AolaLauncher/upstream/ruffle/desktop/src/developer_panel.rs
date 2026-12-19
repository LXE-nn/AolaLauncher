use crate::packet_lab::{self, Format};
use ruffle_core::aola_packet_tap::{self, Direction, PacketRecord};
use std::cell::RefCell;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectionFilter {
    All,
    Tx,
    Rx,
}

struct Panel {
    tab_compose: bool,
    search: String,
    dir_filter: DirectionFilter,
    selected: BTreeSet<u64>,
    inspected_seq: Option<u64>,
    auto_scroll: bool,
    script_text: String,
    repeat_count: u32,
    interval_ms: u32,
    show_converter: bool,
    input_format: Format,
    output_format: Format,
    convert_output: String,
    status: String,
    cached_rev: u64,
    cached_records: Vec<PacketRecord>,
    cached_dropped: u64,
    cached_capacity: usize,
    save_script_name: String,
    save_script_cat: String,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            tab_compose: false,
            search: String::new(),
            dir_filter: DirectionFilter::All,
            selected: BTreeSet::new(),
            inspected_seq: None,
            auto_scroll: true,
            script_text: String::new(),
            repeat_count: 1,
            interval_ms: 0,
            show_converter: false,
            input_format: Format::Json,
            output_format: Format::Hex,
            convert_output: String::new(),
            status: String::new(),
            cached_rev: 0,
            cached_records: Vec::new(),
            cached_dropped: 0,
            cached_capacity: aola_packet_tap::DEFAULT_CAPACITY,
            save_script_name: String::new(),
            save_script_cat: "自定义".to_string(),
        }
    }
}

thread_local! {
    static PANEL: RefCell<Panel> = RefCell::new(Panel::default());
}

fn select_format(ui: &mut egui::Ui, id: &str, format: &mut Format) {
    let labels = [
        (Format::Json, "JSON 文本"),
        (Format::Hex, "十六进制"),
        (Format::Bytes, "字节数组"),
    ];
    let text = labels
        .iter()
        .find(|(item, _)| item == format)
        .map_or("", |(_, label)| *label);
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .show_ui(ui, |ui| {
            for (item, label) in labels {
                ui.selectable_value(format, item, label);
            }
        });
}

fn format_clock(ts_ms: u64) -> String {
    let secs = (ts_ms / 1000) % 86_400;
    let ms = ts_ms % 1000;
    let h = (secs / 3600 + 8) % 24;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

fn format_hex_dump(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (row, chunk) in bytes.chunks(16).enumerate() {
        out.push_str(&format!("{:04X}: ", row * 16));
        for (i, b) in chunk.iter().enumerate() {
            out.push_str(&format!("{b:02X} "));
            if i == 7 {
                out.push(' ');
            }
        }
        for i in chunk.len()..16 {
            out.push_str("   ");
            if i == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        for &b in chunk {
            out.push(if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        out.push_str("|\n");
    }
    out
}

fn export_records_json(records: &[&PacketRecord]) -> Result<String, String> {
    let items: Vec<serde_json::Value> = records
        .iter()
        .map(|r| {
            serde_json::json!({
                "seq": r.seq,
                "time": format_clock(r.timestamp_ms),
                "type": if r.direction == Direction::Tx { "send" } else { "recv" },
                "command": r.command_label,
                "length": r.raw_len,
                "redacted": r.redacted,
                "data": r.summary,
            })
        })
        .collect();
    serde_json::to_string_pretty(&items).map_err(|e| e.to_string())
}

fn record_to_script_line(r: &PacketRecord) -> String {
    if r.redacted {
        return "# [已脱敏凭据消息，已跳过插入]".to_string();
    }
    if r.structured_json.is_some() {
        format!("|#send={}", r.summary)
    } else if let Ok(hex) = packet_lab::encode(&r.bytes, Format::Hex) {
        format!("|#hex={hex}")
    } else {
        format!("|#send={}", r.summary)
    }
}

pub fn show(ui: &mut egui::Ui) {
    PANEL.with_borrow_mut(|panel| {
        let capturing = aola_packet_tap::is_capturing();
        if capturing {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }

        ui.horizontal(|ui| {
            ui.heading("开发者工具");
            ui.add_space(10.0);
            ui.selectable_value(&mut panel.tab_compose, false, "拦截");
            ui.selectable_value(&mut panel.tab_compose, true, "发包");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if capturing {
                    ui.colored_label(
                        egui::Color32::from_rgb(80, 210, 120),
                        "● 正在拦截（明文 JSON · 自动脱敏）",
                    );
                } else {
                    ui.weak("○ 未开始拦截");
                }
            });
        });
        ui.separator();

        if !panel.tab_compose {
            show_capture(ui, panel, capturing);
        } else {
            show_compose(ui, panel);
        }

        if !panel.status.is_empty() {
            ui.separator();
            ui.weak(&panel.status);
        }
    });
}

fn show_capture(ui: &mut egui::Ui, panel: &mut Panel, capturing: bool) {
    let rev = aola_packet_tap::revision();
    if panel.cached_rev != rev {
        let (records, dropped, capacity) = aola_packet_tap::snapshot();
        panel.cached_records = records;
        panel.cached_dropped = dropped;
        panel.cached_capacity = capacity;
        panel.cached_rev = rev;
    }
    let records = &panel.cached_records;
    let dropped = panel.cached_dropped;
    let capacity = panel.cached_capacity;

    let query = panel.search.trim().to_ascii_lowercase();
    let filtered: Vec<&PacketRecord> = records
        .iter()
        .filter(|r| match panel.dir_filter {
            DirectionFilter::All => true,
            DirectionFilter::Tx => r.direction == Direction::Tx,
            DirectionFilter::Rx => r.direction == Direction::Rx,
        })
        .filter(|r| {
            query.is_empty()
                || r.command_label.to_ascii_lowercase().contains(&query)
                || r.summary.to_ascii_lowercase().contains(&query)
        })
        .collect();

    let selected_refs: Vec<&PacketRecord> = filtered
        .iter()
        .copied()
        .filter(|r| panel.selected.contains(&r.seq))
        .collect();

    ui.horizontal_wrapped(|ui| {
        let cap_btn = if capturing {
            egui::Button::new(egui::RichText::new("⏹ 停止拦截").color(egui::Color32::WHITE))
                .fill(egui::Color32::from_rgb(205, 58, 52))
        } else {
            egui::Button::new("▶ 开始拦截")
        };
        if ui.add(cap_btn).clicked() {
            aola_packet_tap::set_capturing(!capturing);
            panel.status = if !capturing {
                "已开启结构化明文拦截（直接抓取 SocketClient 解码后指令，凭据自动脱敏）".into()
            } else {
                "已停止拦截".into()
            };
        }
        if ui
            .add_enabled(!selected_refs.is_empty(), egui::Button::new("复制选中"))
            .clicked()
        {
            let text = selected_refs
                .iter()
                .map(|r| r.summary.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            ui.ctx().copy_text(text);
            panel.status = format!("已复制 {} 条选中数据", selected_refs.len());
        }
        if ui.button("清空列表").clicked() {
            aola_packet_tap::clear();
            panel.selected.clear();
            panel.inspected_seq = None;
            panel.status = "已清空拦截列表".into();
        }
        if ui
            .add_enabled(
                !selected_refs.is_empty(),
                egui::Button::new("插入到发包文本"),
            )
            .clicked()
        {
            for r in &selected_refs {
                if !panel.script_text.is_empty() && !panel.script_text.ends_with('\n') {
                    panel.script_text.push('\n');
                }
                panel.script_text.push_str(&record_to_script_line(r));
            }
            panel.status = format!("已添加 {} 条选中内容到发包文本", selected_refs.len());
        }
        if ui.button("清空发包文本").clicked() {
            panel.script_text.clear();
            panel.status = "已清空发包文本".into();
        }
        let export_set = if selected_refs.is_empty() {
            &filtered
        } else {
            &selected_refs
        };
        if ui
            .add_enabled(!export_set.is_empty(), egui::Button::new("导出 JSON"))
            .clicked()
            && let Some(path) = rfd::FileDialog::new()
                .set_file_name("aola-packets.json")
                .save_file()
        {
            panel.status = match export_records_json(export_set)
                .and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()))
            {
                Ok(()) => format!("已导出 {} 条记录至 {}", export_set.len(), path.display()),
                Err(e) => format!("导出失败：{e}"),
            };
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut panel.search)
                .desired_width(180.0)
                .hint_text("搜索 cmd / 参数关键词..."),
        );
        egui::ComboBox::from_id_salt("dev-dir-filter")
            .width(84.0)
            .selected_text(match panel.dir_filter {
                DirectionFilter::All => "全部方向",
                DirectionFilter::Tx => "仅 send",
                DirectionFilter::Rx => "仅 recv",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut panel.dir_filter, DirectionFilter::All, "全部方向");
                ui.selectable_value(&mut panel.dir_filter, DirectionFilter::Tx, "仅 send");
                ui.selectable_value(&mut panel.dir_filter, DirectionFilter::Rx, "仅 recv");
            });
        ui.checkbox(&mut panel.auto_scroll, "自动滚底");
        let mut raw_tcp = aola_packet_tap::is_raw_tcp_capture();
        if ui
            .checkbox(&mut raw_tcp, "含底层加密字节")
            .on_hover_text("默认仅显示已解码的明文 JSON；勾选后同时记录底层 TCP 原始字节")
            .changed()
        {
            aola_packet_tap::set_raw_tcp_capture(raw_tcp);
        }
        ui.weak(format!("{}/{}", records.len(), capacity));
        if dropped > 0 {
            ui.colored_label(
                egui::Color32::from_rgb(235, 180, 70),
                format!("已覆盖 {dropped} 条"),
            );
        }
    });

    ui.separator();

    if filtered.is_empty() {
        ui.add_space(18.0);
        if records.is_empty() {
            ui.weak("暂无拦截记录。点击上方「▶ 开始拦截」后在游戏里执行任意操作（切背包、进地图、出招等），即可立刻看到明文 {\"cmd\":...,\"id\":...,\"param\":...}。");
        } else {
            ui.weak("当前筛选条件下无匹配记录。");
        }
        return;
    }

    let list_height = (ui.available_height() * 0.54).clamp(160.0, 340.0);
    let all_selected = !filtered.is_empty()
        && filtered.iter().all(|r| panel.selected.contains(&r.seq));
    let mut toggle_all = all_selected;
    ui.horizontal(|ui| {
        if ui.checkbox(&mut toggle_all, "全选").changed() {
            if toggle_all {
                for r in &filtered {
                    panel.selected.insert(r.seq);
                }
            } else {
                panel.selected.clear();
            }
        }
        ui.weak("类型  |  时间  |  数据内容");
    });
    egui::ScrollArea::vertical()
        .id_salt("dev-capture-list")
        .max_height(list_height)
        .stick_to_bottom(panel.auto_scroll)
        .show_rows(ui, 22.0, filtered.len(), |ui, row_range| {
            for rec in &filtered[row_range] {
                ui.horizontal(|ui| {
                    let mut checked = panel.selected.contains(&rec.seq);
                    if ui.checkbox(&mut checked, "").changed() {
                        if checked {
                            panel.selected.insert(rec.seq);
                        } else {
                            panel.selected.remove(&rec.seq);
                        }
                    }
                    let (dir_str, dir_color) = match rec.direction {
                        Direction::Tx => ("send", egui::Color32::from_rgb(95, 180, 255)),
                        Direction::Rx => ("recv", egui::Color32::from_rgb(100, 215, 145)),
                    };
                    ui.colored_label(dir_color, dir_str);
                    ui.monospace(format_clock(rec.timestamp_ms));
                    let is_inspected = panel.inspected_seq == Some(rec.seq);
                    let preview: String = rec.summary.chars().take(120).collect();
                    if ui
                        .selectable_label(is_inspected, egui::RichText::new(preview).monospace())
                        .clicked()
                    {
                        panel.inspected_seq = Some(rec.seq);
                    }
                });
            }
        });

    ui.separator();

    let inspected = panel
        .inspected_seq
        .and_then(|seq| records.iter().find(|r| r.seq == seq))
        .or_else(|| filtered.last().copied());

    if let Some(rec) = inspected {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "详情 #{} · {} · {} · {} B",
                rec.seq,
                if rec.direction == Direction::Tx {
                    "send"
                } else {
                    "recv"
                },
                rec.command_label,
                rec.raw_len
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!rec.redacted, egui::Button::new("插入到发包文本"))
                    .clicked()
                {
                    if !panel.script_text.is_empty() && !panel.script_text.ends_with('\n') {
                        panel.script_text.push('\n');
                    }
                    panel.script_text.push_str(&record_to_script_line(rec));
                    panel.tab_compose = true;
                    panel.status = format!("已将 #{} 插入发包文本", rec.seq);
                }
                if ui.button("复制详情").clicked() {
                    let text = rec
                        .structured_json
                        .clone()
                        .unwrap_or_else(|| format_hex_dump(&rec.bytes));
                    ui.ctx().copy_text(text);
                    panel.status = format!("已复制 #{} 详情", rec.seq);
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt("dev-detail-scroll")
            .show(ui, |ui| {
                if let Some(pretty) = &rec.structured_json {
                    ui.add(
                        egui::TextEdit::multiline(&mut pretty.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(6),
                    );
                } else if !rec.bytes.is_empty() {
                    let dump = format_hex_dump(&rec.bytes);
                    ui.add(
                        egui::TextEdit::multiline(&mut dump.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(5),
                    );
                } else if rec.redacted {
                    ui.colored_label(egui::Color32::from_rgb(235, 180, 70), &rec.summary);
                }
            });
    }
}

fn show_compose(ui: &mut egui::Ui, panel: &mut Panel) {
    let socket_ready = aola_packet_tap::is_online_socket_ready();
    let queued_count = aola_packet_tap::pending_online_send_count();
    if queued_count > 0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }

    ui.horizontal_wrapped(|ui| {
        ui.label("执行次数：");
        ui.add(egui::DragValue::new(&mut panel.repeat_count).range(1..=100));
        ui.add_space(12.0);
        ui.label("间隔时间：");
        ui.add(egui::DragValue::new(&mut panel.interval_ms).range(0..=60_000));
        ui.label("ms");
        ui.add_space(12.0);
        if socket_ready {
            ui.colored_label(egui::Color32::from_rgb(80, 210, 120), "● 游戏连接已就绪");
        } else {
            ui.colored_label(
                egui::Color32::from_rgb(235, 180, 70),
                "○ 等待游戏完成一次通信后就绪",
            );
        }
        if queued_count > 0 {
            ui.add_space(8.0);
            ui.colored_label(
                egui::Color32::from_rgb(95, 180, 255),
                format!("待发送：{queued_count} 条"),
            );
            if ui.button("停止队列").clicked() {
                aola_packet_tap::clear_online_sends();
                panel.status = "已清空待发送队列".into();
            }
        }
    });

    ui.add(
        egui::TextEdit::multiline(&mut panel.script_text)
            .font(egui::TextStyle::Monospace)
            .desired_width(f32::INFINITY)
            .desired_rows(10)
            .hint_text("每行一条指令，例如：\n|#send={\"cmd\":\"1404\",\"id\":13,\"param\":{\"reqPSId\":0,\"turn\":2}}\n|#delay=500"),
    );

    ui.horizontal_wrapped(|ui| {
        if ui.button("添加延时").clicked() {
            if !panel.script_text.is_empty() && !panel.script_text.ends_with('\n') {
                panel.script_text.push('\n');
            }
            panel.script_text.push_str("|#delay=500");
        }
        if ui
            .add_enabled(socket_ready, egui::Button::new("执行脚本"))
            .clicked()
        {
            match build_online_send_queue(
                &panel.script_text,
                panel.repeat_count,
                panel.interval_ms,
            ) {
                Ok(items) => {
                    let n = items.len();
                    aola_packet_tap::enqueue_online_sends(items);
                    panel.status = format!("已提交 {n} 条指令到当前游戏 SocketClient 发送队列");
                }
                Err(e) => panel.status = format!("脚本解析失败：{e}"),
            }
        }
        if ui.button("保存脚本").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .set_file_name("aola-script.txt")
                .save_file()
        {
            panel.status = match std::fs::write(&path, &panel.script_text) {
                Ok(()) => format!("已保存脚本至 {}", path.display()),
                Err(e) => format!("保存失败：{e}"),
            };
        }
        if ui.button("载入脚本").clicked()
            && let Some(path) = rfd::FileDialog::new().pick_file()
        {
            panel.status = match read_sample(&path) {
                Ok(text) => {
                    panel.script_text = text;
                    format!("已载入脚本 {}", path.display())
                }
                Err(e) => format!("载入失败：{e}"),
            };
        }
        ui.checkbox(&mut panel.show_converter, "格式互转工具");
    });

    ui.horizontal_wrapped(|ui| {
        ui.label("存入脚本库：");
        ui.add(
            egui::TextEdit::singleline(&mut panel.save_script_name)
                .desired_width(150.0)
                .hint_text("脚本名称，如：每日活跃"),
        );
        egui::ComboBox::from_id_salt("dev-save-script-cat")
            .selected_text(&panel.save_script_cat)
            .show_ui(ui, |ui| {
                for cat in ["日常", "活动", "商店", "剧情", "自定义"] {
                    ui.selectable_value(&mut panel.save_script_cat, cat.to_string(), cat);
                }
            });
        if ui.button("保存到自定义脚本").clicked() {
            match crate::aola_plugins::save_script_from_developer(
                panel.save_script_name.clone(),
                panel.save_script_cat.clone(),
                panel.script_text.clone(),
                panel.repeat_count,
                panel.interval_ms,
            ) {
                Ok(msg) => {
                    panel.status = msg;
                    panel.save_script_name.clear();
                }
                Err(e) => panel.status = format!("存入脚本库失败：{e}"),
            }
        }
    });

    if panel.show_converter {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("从");
            select_format(ui, "conv-in", &mut panel.input_format);
            ui.label("转为");
            select_format(ui, "conv-out", &mut panel.output_format);
            if ui.button("转换首条消息").clicked() {
                let first = first_payload_line(&panel.script_text);
                match packet_lab::decode(&first, panel.input_format)
                    .and_then(|b| packet_lab::encode(&b, panel.output_format))
                {
                    Ok(out) => {
                        panel.convert_output = out;
                        panel.status = "格式转换成功".into();
                    }
                    Err(e) => {
                        panel.convert_output.clear();
                        panel.status = format!("转换失败：{e}");
                    }
                }
            }
            if ui
                .add_enabled(
                    !panel.convert_output.is_empty(),
                    egui::Button::new("复制结果"),
                )
                .clicked()
            {
                ui.ctx().copy_text(panel.convert_output.clone());
            }
        });
        if !panel.convert_output.is_empty() {
            ui.add(
                egui::TextEdit::multiline(&mut panel.convert_output.as_str())
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(3),
            );
        }
    }
}

fn first_payload_line(script: &str) -> String {
    for line in script.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("|#delay=") {
            continue;
        }
        if let Some(rest) = t.strip_prefix("|#send=").or_else(|| t.strip_prefix("|#hex=")) {
            return rest.trim().to_string();
        }
        return t.to_string();
    }
    String::new()
}

fn build_online_send_queue(
    script: &str,
    repeat: u32,
    interval_ms: u32,
) -> Result<Vec<aola_packet_tap::QueuedOnlineSend>, String> {
    enum Step {
        Send {
            id: i32,
            cmd: String,
            param: serde_json::Value,
        },
        Delay(u64),
    }
    let mut steps = Vec::new();
    for (idx, line) in script.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(ms_str) = t.strip_prefix("|#delay=") {
            let ms = ms_str
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("第 {} 行延时格式无效", idx + 1))?;
            steps.push(Step::Delay(ms.min(60_000)));
            continue;
        }
        let json_str = t.strip_prefix("|#send=").unwrap_or(t).trim();
        let val: serde_json::Value = serde_json::from_str(json_str)
            .map_err(|e| format!("第 {} 行 JSON 无效：{e}", idx + 1))?;
        let cmd = val
            .get("cmd")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("第 {} 行缺少字符串字段 cmd", idx + 1))?
            .to_string();
        let id = val
            .get("id")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| format!("第 {} 行缺少整数扩展号 id", idx + 1))? as i32;
        let param = val
            .get("param")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        steps.push(Step::Send { id, cmd, param });
    }
    if !steps.iter().any(|s| matches!(s, Step::Send { .. })) {
        return Err("脚本中没有可发送的 |#send={\"cmd\":...,\"id\":...,\"param\":...} 指令".into());
    }
    let mut out = Vec::new();
    let mut cursor = std::time::Instant::now();
    let gap = std::time::Duration::from_millis(u64::from(interval_ms));
    for r in 0..repeat.clamp(1, 100) {
        if r > 0 && interval_ms > 0 {
            cursor += gap;
        }
        for step in &steps {
            match step {
                Step::Delay(ms) => cursor += std::time::Duration::from_millis(*ms),
                Step::Send { id, cmd, param } => {
                    out.push(aola_packet_tap::QueuedOnlineSend {
                        id: *id,
                        cmd: cmd.clone(),
                        param: param.clone(),
                        send_at: cursor,
                    });
                    if interval_ms > 0 {
                        cursor += gap;
                    }
                }
            }
        }
    }
    Ok(out)
}

fn read_sample(path: &std::path::Path) -> Result<String, String> {
    let limit = (packet_lab::MAX_FRAME * 8) as u64;
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.len() > limit {
        return Err("文件过大".into());
    }
    std::fs::read_to_string(path).map_err(|error| error.to_string())
}
