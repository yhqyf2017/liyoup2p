//! liyou-agent 子进程托管。协议与 gui-wails 保持一致：
//! 命令行参数 + stdout 日志 + 本机 Bearer 管理接口。

use crate::config::{ws_url, MapRule, SessionState, DEFAULT_PLATFORM_URL};
use anyhow::{bail, Result};
use rand::RngCore;
use regex::Regex;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum AgentEvent {
    Log(String),
    ReadyChanged(bool),
    Exited { unexpected: bool },
}

#[derive(Default)]
pub struct AgentRuntime {
    pub running: AtomicBool,
    stopping: AtomicBool,
    generation: AtomicU64,
    start_mutex: Mutex<()>,
    child: Mutex<Option<Child>>,
    pub admin: Mutex<Option<(String, String)>>,
    tx: Mutex<Option<Sender<AgentEvent>>>,
}

impl AgentRuntime {
    pub fn new(tx: Sender<AgentEvent>) -> Arc<Self> {
        Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            ..Self::default()
        })
    }

    fn emit(&self, event: AgentEvent) {
        if let Ok(tx) = self.tx.lock() {
            if let Some(tx) = tx.as_ref() {
                let _ = tx.send(event);
            }
        }
    }

    pub fn log(&self, text: impl Into<String>) {
        self.emit(AgentEvent::Log(text.into()));
    }

    pub fn admin_addr_token(&self) -> Option<(String, String)> {
        self.admin.lock().ok()?.clone()
    }

    /// 管理通道尚未就绪时，短暂等待 Agent 输出就绪行。
    pub fn wait_admin(&self, timeout: Duration) -> Option<(String, String)> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if let Some(pair) = self.admin_addr_token() {
                return Some(pair);
            }
            if !self.running.load(Ordering::SeqCst) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.admin_addr_token()
    }

    pub fn start(
        self: &Arc<Self>,
        session: &SessionState,
        mappings: &[MapRule],
        hosts: &[String],
    ) -> Result<()> {
        let _start_guard = self.start_mutex.lock().unwrap();
        if self.child.lock().unwrap().is_some() || self.stopping.load(Ordering::SeqCst) {
            bail!("正在断开连接，请稍候");
        }
        if self.running.load(Ordering::SeqCst) {
            bail!("连接已在使用中，请先断开");
        }
        if session.device_token.is_empty() {
            bail!("登录信息已失效，请重新登录");
        }
        let platform_ws = if crate::config::release_mode() {
            ws_url(DEFAULT_PLATFORM_URL)
        } else if session.platform_ws.is_empty() {
            bail!("登录信息已失效，请重新登录")
        } else {
            session.platform_ws.clone()
        };
        let exe = locate_agent_exe()?;
        let token = random_hex_16();

        let mut cmd = Command::new(&exe);
        cmd.current_dir(exe.parent().unwrap_or_else(|| std::path::Path::new(".")));
        cmd.args([
            "--role",
            &session.device_role,
            "--platform",
            &platform_ws,
            "--device-token",
            &session.device_token,
        ]);
        if !session.device_name.trim().is_empty() {
            cmd.args(["--name", session.device_name.trim()]);
        }

        if session.device_role == "client" {
            let mut count = 0;
            for m in mappings {
                if m.remote > 0 && !m.local.trim().is_empty() {
                    let spec = if m.host.trim().is_empty() {
                        format!("{}:{}", m.remote, m.local.trim())
                    } else {
                        format!("{}:{}:{}", m.host.trim(), m.remote, m.local.trim())
                    };
                    cmd.args(["--map", &spec]);
                    count += 1;
                }
            }
            if count == 0 {
                bail!("客户端模式至少需要一条端口映射");
            }
        } else {
            if let Some(first) = mappings.first() {
                if first.remote > 0 {
                    cmd.args(["--port", &first.remote.to_string()]);
                }
            }
            let mut seen = vec!["127.0.0.1".to_string()];
            let mut added = false;
            for host in hosts {
                let host = host.trim();
                if host.is_empty() || seen.iter().any(|h| h.eq_ignore_ascii_case(host)) {
                    continue;
                }
                crate::rules::validate_host_input(host)
                    .map_err(|e| anyhow::anyhow!("内网主机 {host:?}：{e}"))?;
                if !added {
                    cmd.args(["--hosts", "127.0.0.1"]);
                    added = true;
                }
                cmd.args(["--hosts", host]);
                seen.push(host.to_string());
            }
        }

        cmd.args(["--admin", "127.0.0.1:0", "--admin-token", &token]);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!("程序文件不完整，请重新安装")
            } else {
                anyhow::anyhow!("启动连接失败：{}", crate::userlog::user_err(&e.to_string()))
            }
        })?;

        let generation = {
            let mut guard = self.child.lock().unwrap();
            if guard.is_some() {
                // 不覆盖仍在回收的旧句柄；新拉起的进程由这里终止。
                let _ = child.kill();
                bail!("正在断开连接，请稍候");
            }

            // 先发布新代际并提交 child，再启动 reader 和退出等待线程。
            let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            self.stopping.store(false, Ordering::SeqCst);
            *self.admin.lock().unwrap() = None;
            *guard = Some(child);
            self.running.store(true, Ordering::SeqCst);

            let child = guard.as_mut().unwrap();
            if let Some(stdout) = child.stdout.take() {
                self.spawn_reader(stdout, generation);
            }
            if let Some(stderr) = child.stderr.take() {
                self.spawn_reader(stderr, generation);
            }
            // 持有 child 锁发送，确保旧代无法在新一代提交后补发热度事件。
            self.emit(AgentEvent::Log("正在建立连接…".into()));
            generation
        };

        let rt = self.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(200));
            match rt.reap_exited(generation) {
                Some(unexpected) => {
                    rt.finish_exit(generation, unexpected);
                    break;
                }
                None if !rt.is_current(generation) => break,
                None => {}
            }
        });
        Ok(())
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }

    fn emit_current(&self, generation: u64, event: AgentEvent) {
        if self.is_current(generation) {
            self.emit(event);
        }
    }

    fn reap_exited(&self, generation: u64) -> Option<bool> {
        if !self.is_current(generation) {
            return None;
        }
        let mut guard = self.child.lock().ok()?;
        let child = guard.as_mut()?;
        let status = match child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(_) => {
                *guard = None;
                return Some(true);
            }
        };
        let _ = child.wait();
        *guard = None;
        Some(!self.stopping.load(Ordering::SeqCst) && !status.success())
    }

    fn finish_exit(&self, generation: u64, unexpected: bool) {
        if !self.is_current(generation) {
            return;
        }
        self.running.store(false, Ordering::SeqCst);
        self.stopping.store(false, Ordering::SeqCst);
        *self.admin.lock().unwrap() = None;
        self.emit(AgentEvent::Exited { unexpected });
    }

    fn spawn_reader(
        self: &Arc<Self>,
        reader: impl std::io::Read + Send + 'static,
        generation: u64,
    ) {
        let rt = self.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(reader);
            let admin_re = Regex::new(
                r"管理通道已就绪：http://([0-9a-zA-Z.:]+)（token=([0-9a-fA-F]{16,64})[），]",
            )
            .unwrap();
            for line in reader.lines().map_while(Result::ok) {
                if !rt.is_current(generation) {
                    break;
                }
                if let Some(caps) = admin_re.captures(&line) {
                    if let (Some(addr), Some(token)) = (caps.get(1), caps.get(2)) {
                        if rt.is_current(generation) {
                            *rt.admin.lock().unwrap() =
                                Some((addr.as_str().to_string(), token.as_str().to_string()));
                        }
                    }
                }
                if line.contains("信令通道就绪") {
                    rt.emit_current(generation, AgentEvent::ReadyChanged(true));
                } else if line.contains("信令连接断开") || line.contains("连接平台失败")
                {
                    rt.emit_current(generation, AgentEvent::ReadyChanged(false));
                }
                if let Some(text) = crate::userlog::userize_agent_line(&line) {
                    rt.emit_current(generation, AgentEvent::Log(text));
                }
            }
        });
    }

    pub fn stop(&self) {
        let had_child = self.child.lock().unwrap().is_some();
        if !self.running.swap(false, Ordering::SeqCst) && !had_child {
            return;
        }
        self.stopping.store(true, Ordering::SeqCst);
        *self.admin.lock().unwrap() = None;
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
        self.log("正在断开连接…");
    }

    /// 供退出和升级使用：终止当前代并限时回收，不无限阻塞界面线程的调用者。
    /// 应在后台线程调用；事件循环退出后调用也可。
    pub fn stop_and_wait(&self, timeout: Duration) -> bool {
        let _start_guard = match self.start_mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.stop();
        let generation = self.generation.load(Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(unexpected) = self.reap_exited(generation) {
                self.finish_exit(generation, unexpected);
                return true;
            }
            if self.child.lock().map(|g| g.is_none()).unwrap_or(true) {
                self.finish_exit(generation, false);
                return true;
            }
            if Instant::now() >= deadline {
                if let Some(child) = self.child.lock().unwrap().as_mut() {
                    let _ = child.kill();
                }
                std::thread::sleep(Duration::from_millis(100));
                if let Some(unexpected) = self.reap_exited(generation) {
                    self.finish_exit(generation, unexpected);
                    return true;
                }
                return false;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    pub fn shutdown(&self) {
        let _ = self.stop_and_wait(Duration::from_secs(3));
        if let Ok(mut tx) = self.tx.lock() {
            *tx = None;
        }
    }
}

fn random_hex_16() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn locate_agent_exe() -> Result<PathBuf> {
    let name = if cfg!(windows) {
        "liyou-agent.exe"
    } else {
        "liyou-agent"
    };
    if let Ok(path) = std::env::var("LIYOU_AGENT_EXE") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Ok(p);
        }
        bail!("程序文件不完整，请重新安装");
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join(name));
                if let Some(parent) = parent.parent() {
                    candidates.push(parent.join(name));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(name));
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join(name));
        }
    }
    // cargo run 时 manifest 目录为 gui-slint，仓库根在上一级。
    let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(parent) = manifest_root.parent() {
        candidates.push(parent.join(name));
    }
    // 试用阶段单独复制 exe 时，兜底使用同机正式安装目录中的 Agent。
    #[cfg(windows)]
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("LiLink").join(name));
    }
    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from("/Applications/LiLink.app/Contents/MacOS").join(name));
    for p in candidates {
        if p.is_file() {
            return Ok(p);
        }
    }
    bail!("程序文件不完整，请重新安装")
}
