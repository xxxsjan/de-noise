/// 调试日志模块
/// 使用 BufWriter 缓存写入，避免音频线程阻塞

use std::fs::{OpenOptions, File};
use std::io::{Write, BufWriter};
use std::path::PathBuf;
use std::sync::Mutex;
use chrono::Local;

static DEBUG_LOG: Mutex<Option<BufWriter<File>>> = Mutex::new(None);

pub fn init_debug_log(log_dir: Option<PathBuf>) {
    if let Some(dir) = log_dir {
        let _ = std::fs::create_dir_all(&dir);
        let log_path = dir.join(format!("dmdenoise_{}.log", Local::now().format("%Y%m%d_%H%M%S")));
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let mut lock = DEBUG_LOG.lock().unwrap();
            *lock = Some(BufWriter::new(file));
        }
    }
}

pub fn debug_log(msg: &str) {
    let timestamp = Local::now().format("%H:%M:%S%.3f");
    let line = format!("[{}] {}\n", timestamp, msg);
    print!("{}", line);
    if let Ok(mut lock) = DEBUG_LOG.lock() {
        if let Some(ref mut writer) = *lock {
            let _ = writer.write_all(line.as_bytes());
            let _ = writer.flush();
        }
    }
}

pub fn debug_log_dev(msg: &str) {
    // 开发环境下的额外日志，可扩展
    debug_log(msg);
}

pub fn flush_debug_log() {
    if let Ok(mut lock) = DEBUG_LOG.lock() {
        if let Some(ref mut writer) = *lock {
            let _ = writer.flush();
        }
    }
}