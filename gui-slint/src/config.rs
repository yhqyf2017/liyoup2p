//! 与旧版 gui-wails 完全一致的落盘格式：
//! - %ProgramData%\LiYouP2P\gui.json
//! - %ProgramData%\LiYouP2P\settings.json
//! macOS 使用 ~/Library/Application Support/LiYouP2P。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_PLATFORM_URL: &str = "http://jyly8888.gnway.vip:58894";
pub const REDACTED_URL: &str = "服务器";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserInfo {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub tenant_id: i64,
    #[serde(default)]
    pub tenant: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MapRule {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(default)]
    pub remote: i32,
    #[serde(default)]
    pub local: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionState {
    #[serde(default)]
    pub platform_url: String,
    #[serde(default)]
    pub platform_ws: String,
    #[serde(default)]
    pub user: UserInfo,
    #[serde(default)]
    pub device_uid: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub device_role: String,
    #[serde(default)]
    pub device_token: String,
    /// 平台返回的企业名称；旧版会话没有该字段时为空，界面回退显示租户编码。
    #[serde(default)]
    pub tenant_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mappings: Vec<MapRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LoginHint {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub tenant: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub pass: String,
    #[serde(default)]
    pub dev_name: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SavedRules {
    #[serde(default)]
    pub rules: Vec<MapRule>,
    #[serde(default)]
    pub hosts: Vec<String>,
}

pub fn release_mode() -> bool {
    if std::env::var("LILINK_DEV").ok().as_deref() == Some("1") {
        return false;
    }
    option_env!("LIYOU_RELEASE") == Some("true") || !cfg!(debug_assertions)
}

pub fn data_dir() -> PathBuf {
    // 自动化测试/试用隔离：避免读写正式登录信息与规则。
    if let Ok(dir) = std::env::var("LILINK_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(base) = std::env::var("ProgramData") {
            if !base.trim().is_empty() {
                return PathBuf::from(base).join("LiYouP2P");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("LiYouP2P");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(base) = std::env::var("XDG_CONFIG_HOME") {
            if !base.trim().is_empty() {
                return PathBuf::from(base).join("LiYouP2P");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("LiYouP2P");
        }
    }
    PathBuf::from(".").join("LiYouP2P")
}

pub fn session_path() -> PathBuf {
    data_dir().join("gui.json")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn ws_url(base: &str) -> String {
    let ws = base
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    format!("{ws}/ws")
}

pub fn normalize_base_url(input: &str) -> Result<String> {
    let mut u = input.trim().to_string();
    if u.is_empty() {
        anyhow::bail!("服务器地址不能为空");
    }
    if !u.contains("://") {
        u = format!("http://{u}");
    }
    while u.ends_with('/') {
        u.pop();
    }
    Ok(u)
}

/// 读取旧会话。地址占位或缺失时还原为内置平台地址。
pub fn restore_session() -> Option<SessionState> {
    let data = fs::read(session_path()).ok()?;
    let mut s: SessionState = serde_json::from_slice(&data).ok()?;
    if s.device_token.is_empty() {
        return None;
    }
    if s.platform_url.is_empty() || s.platform_url == REDACTED_URL {
        s.platform_url = DEFAULT_PLATFORM_URL.to_string();
    }
    if s.platform_ws.is_empty() || s.platform_ws == REDACTED_URL {
        s.platform_ws = ws_url(DEFAULT_PLATFORM_URL);
    }
    Some(s)
}

/// 与旧版一致：正式包不把平台地址明文写入 gui.json。
pub fn save_session(s: &SessionState) -> Result<()> {
    fs::create_dir_all(data_dir())?;
    let mut out = s.clone();
    if release_mode() {
        if !out.platform_url.is_empty() {
            out.platform_url = REDACTED_URL.to_string();
        }
        if !out.platform_ws.is_empty() {
            out.platform_ws = REDACTED_URL.to_string();
        }
    }
    let text = serde_json::to_string_pretty(&out)?;
    atomic_write(&session_path(), text.as_bytes())?;
    Ok(())
}

pub fn remove_session() {
    let _ = fs::remove_file(session_path());
}

pub fn read_settings() -> Map<String, Value> {
    fs::read(settings_path())
        .ok()
        .and_then(|data| serde_json::from_slice::<Map<String, Value>>(&data).ok())
        .unwrap_or_default()
}

use std::sync::{Mutex, OnceLock};

fn settings_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[allow(dead_code)]
pub fn write_settings(map: &Map<String, Value>) -> Result<()> {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    write_settings_unlocked(map)
}

fn write_settings_unlocked(map: &Map<String, Value>) -> Result<()> {
    fs::create_dir_all(data_dir())?;
    let mut text = serde_json::to_string_pretty(map)?;
    text.push('\n');
    atomic_write(&settings_path(), text.as_bytes())?;
    Ok(())
}

/// 同目录临时文件写入后再改名，避免写一半或异常断电破坏配置。
fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(parent)?;
    let unique = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config"),
        std::process::id()
    );
    let tmp = parent.join(unique);
    let result = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Windows 下 rename 不能直接覆盖已有文件，先移走旧文件并在失败时恢复。
        #[cfg(windows)]
        if path.exists() {
            let backup = parent.join(format!(
                ".{}.{}.bak",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("config"),
                std::process::id()
            ));
            let _ = fs::remove_file(&backup);
            fs::rename(path, &backup)?;
            if let Err(error) = fs::rename(&tmp, path) {
                let _ = fs::rename(&backup, path);
                return Err(error.into());
            }
            let _ = fs::remove_file(&backup);
            return Ok(());
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn get_saved_login() -> LoginHint {
    read_settings()
        .get("login")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub fn save_login_hint(hint: &LoginHint) {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut map = read_settings();
    if let Ok(v) = serde_json::to_value(hint) {
        map.insert("login".to_string(), v);
        let _ = write_settings_unlocked(&map);
    }
}

pub fn get_saved_rules() -> SavedRules {
    let map = read_settings();
    let mut out = SavedRules::default();
    if let Some(Value::Array(items)) = map.get("rules") {
        for item in items {
            if let Ok(rule) = serde_json::from_value::<MapRule>(item.clone()) {
                if rule.remote > 0 && !rule.local.is_empty() {
                    out.rules.push(rule);
                }
            }
        }
    }
    if let Some(Value::Array(items)) = map.get("hosts") {
        for item in items {
            if let Some(host) = item.as_str() {
                if !host.is_empty() && !host.eq_ignore_ascii_case("127.0.0.1") {
                    out.hosts.push(host.to_string());
                }
            }
        }
    }
    out
}

pub fn save_rules_hint(rules: &[MapRule], hosts: &[String]) {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut map = read_settings();
    if let Ok(v) = serde_json::to_value(rules) {
        map.insert("rules".to_string(), v);
    }
    if let Ok(v) = serde_json::to_value(hosts) {
        map.insert("hosts".to_string(), v);
    }
    let _ = write_settings_unlocked(&map);
}

pub fn load_autostart_pref() -> Option<bool> {
    read_settings().get("autostart").and_then(Value::as_bool)
}

pub fn save_autostart_pref(on: bool) -> Result<()> {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut map = read_settings();
    map.insert("autostart".to_string(), Value::Bool(on));
    write_settings_unlocked(&map)
}

pub fn get_autostart() -> bool {
    load_autostart_pref().unwrap_or(true)
}

pub fn get_light_theme() -> bool {
    read_settings()
        .get("theme")
        .and_then(Value::as_str)
        .map(|theme| theme == "light")
        .unwrap_or(false)
}

pub fn save_theme(light: bool) -> Result<()> {
    let _guard = settings_write_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut map = read_settings();
    map.insert(
        "theme".to_string(),
        Value::String(if light { "light" } else { "dark" }.to_string()),
    );
    write_settings_unlocked(&map)
}
