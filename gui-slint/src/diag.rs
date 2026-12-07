//! 供支持排查的本地诊断日志。用户界面只显示脱敏后的业务语言。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

pub fn log_path() -> PathBuf {
    crate::config::data_dir().join("logs").join("slint-ui.log")
}

pub fn log(message: impl AsRef<str>) {
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        // 单文件超过 4 MB 时保留一个备份，避免长期运行无限增长。
        if file
            .metadata()
            .map(|m| m.len() > 4 * 1024 * 1024)
            .unwrap_or(false)
        {
            drop(file);
            let backup = path.with_extension("log.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&path, backup);
            file = match OpenOptions::new().create(true).append(true).open(&path) {
                Ok(file) => file,
                Err(_) => return,
            };
        }
        let _ = writeln!(
            file,
            "{} [pid:{}] {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            std::process::id(),
            message.as_ref()
        );
    }
}

pub fn init_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(format!("PANIC: {info}"));
        previous(info);
    }));
    log("应用启动");
}
