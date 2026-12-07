use serde_json::json;
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use winit::window::Window;

struct Sample {
    path: PathBuf,
    first: Option<Instant>,
    first_unix_us: u128,
    last: Option<Instant>,
    intervals_us: Vec<u64>,
}

thread_local! {
    static SAMPLE: RefCell<Option<Sample>> = const { RefCell::new(None) };
}

pub fn metadata() {
    if let Some(path) = std::env::var_os("AOLA_BENCH_OUTPUT") {
        SAMPLE.with_borrow_mut(|state| *state = Some(Sample {
            path: path.into(), first: None, first_unix_us: 0, last: None, intervals_us: Vec::new(),
        }));
    }
}

pub fn presented(window: &Window) {
    SAMPLE.with_borrow_mut(|state| {
        let Some(sample) = state else { return };
        let now = Instant::now();
        let first = *sample.first.get_or_insert_with(|| {
            sample.first_unix_us = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default().as_micros();
            now
        });
        if now - first < Duration::from_secs(2) { return; }
        if let Some(last) = sample.last.replace(now) {
            sample.intervals_us.push((now - last).as_micros() as u64);
        }
        if now - first < Duration::from_secs(17) { return; }
        let size = window.inner_size();
        let monitor = window.current_monitor().map(|m| {
            json!({"name":m.name(), "width":m.size().width, "height":m.size().height,
                   "refresh_mHz":m.refresh_rate_millihertz()})
        });
        let result = json!({"first_present_unix_us":sample.first_unix_us as u64,
            "player_pid":std::process::id(), "intervals_us":sample.intervals_us,
            "width":size.width, "height":size.height, "scale":window.scale_factor(), "monitor":monitor});
        let staged = sample.path.with_extension("tmp");
        if let Err(err) = std::fs::write(&staged, result.to_string())
            .and_then(|_| std::fs::rename(staged, &sample.path)) {
            eprintln!("写入本地基准结果失败 {err}");
        }
        *state = None;
    });
}
