#![cfg_attr(windows, windows_subsystem = "windows")]

mod agent;
mod api;
mod config;
mod diag;
mod platform;
mod rules;
mod update;
mod userlog;

use agent::{AgentEvent, AgentRuntime};
use anyhow::Result;
use config::{MapRule, SessionState};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

slint::include_modules!();

struct AppState {
    session: Option<SessionState>,
    mappings: Vec<MapRule>,
    hosts: Vec<String>,
    declared_ports: Vec<String>,
    logs: Vec<String>,
}

fn main() {
    diag::init_panic_hook();
    diag::log("启动参数已接收");
    if update::run_restart_helper() {
        return;
    }
    if let Err(error) = run() {
        diag::log(format!("应用退出：{error:#}"));
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let title: Vec<u16> = "励联\0".encode_utf16().collect();
            let text: Vec<u16> =
                "程序无法启动或意外退出。请重新打开；如仍失败，请联系管理员并提供诊断日志。\0"
                    .encode_utf16()
                    .collect();
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn run() -> Result<()> {
    // 远程桌面或显卡驱动异常时，GPU 后端可能不绘制客户区；默认使用稳定的软件渲染。
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "software");
    }

    // 与旧版共用互斥体；试用期间可用 LILINK_ALLOW_MULTI=1 启动多个实例调试。
    let Some(_single_instance) = platform::check_single_instance()? else {
        return Ok(()); // 已通知旧版唤起窗口，第二实例退出。
    };
    let wake_event = platform::create_show_wake_event().unwrap_or(0);

    let (tx, rx) = mpsc::channel::<AgentEvent>();
    let agent = AgentRuntime::new(tx);
    let state = Arc::new(Mutex::new(AppState {
        session: None,
        mappings: Vec::new(),
        hosts: Vec::new(),
        declared_ports: Vec::new(),
        logs: Vec::new(),
    }));

    let autostart_boot = std::env::args().any(|arg| arg == "--autostart");
    let check_update_boot = std::env::args().any(|arg| arg == "--check-update");
    let ui = AppWindow::new()?;
    ui.set_light_theme(config::get_light_theme());
    enable_title_bar_theme(&ui, ui.get_light_theme());
    ui.set_release(config::release_mode());
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    #[cfg(target_os = "macos")]
    {
        ui.set_ui_font_family("PingFang SC".into());
        ui.set_log_font_family("Menlo".into());
    }
    #[cfg(not(target_os = "macos"))]
    {
        ui.set_ui_font_family("Microsoft YaHei UI".into());
        ui.set_log_font_family("Consolas".into());
    }
    ui.set_autostart(config::get_autostart());
    if !config::release_mode() {
        ui.set_platform(config::DEFAULT_PLATFORM_URL.into());
    }

    let hint = config::get_saved_login();
    ui.set_tenant(hint.tenant.into());
    ui.set_username(hint.user.into());
    ui.set_password(hint.pass.into());
    ui.set_dev_name(hint.dev_name.into());
    if hint.role == "server" || hint.role == "client" {
        ui.set_role(hint.role.into());
    }
    if !config::release_mode() && !hint.platform.is_empty() {
        ui.set_platform(hint.platform.into());
    }

    // 与旧版一致：默认开启，并按当前程序路径刷新启动项；用户关闭后尊重其选择。
    if let Err(error) = platform::ensure_autostart() {
        diag::log(format!("同步开机自启失败：{error:#}"));
    }

    // 恢复旧版 gui.json：登录态、映射保持原样；
    // 服务端白名单合并 settings.json 中的历史记忆，避免旧版未落盘字段丢失。
    if let Some(mut session) = config::restore_session() {
        let saved = config::get_saved_rules();
        for host in saved.hosts {
            if !session.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
                session.hosts.push(host);
            }
        }
        apply_session(&ui, &state, session);
        append_log(&ui, &state, "已恢复上次登录状态");
    } else {
        ui.set_page("login".into());
    }

    // Agent 事件回到 UI 线程；普通日志按批合并，避免高频日志造成事件积压。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        std::thread::spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut events = vec![first];
                while events.len() < 100 {
                    match rx.try_recv() {
                        Ok(event) => events.push(event),
                        Err(_) => break,
                    }
                }
                let weak = weak.clone();
                let state = state.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let mut logs = Vec::new();
                    for event in events {
                        match event {
                            AgentEvent::ReadyChanged(ready) => ui.set_connected(ready),
                            AgentEvent::Log(text) => logs.push(text),
                            AgentEvent::Exited { unexpected } => {
                                ui.set_running(false);
                                ui.set_connected(false);
                                clear_declared_ports(&ui, &state);
                                refresh_mappings(&ui, &state, false);
                                logs.push(if unexpected {
                                    "连接意外中断，请重新连接".to_string()
                                } else {
                                    "连接已断开".to_string()
                                });
                            }
                        }
                    }
                    for text in &logs {
                        remember_declared_ports(&ui, &state, text);
                    }
                    append_logs(&ui, &state, logs);
                });
            }
        });
    }

    // 登录（网络请求放到工作线程，避免界面卡死）。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_login(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            ui.set_busy(true);
            ui.set_message("".into());
            ui.set_login_status("正在验证账号并登记设备…".into());

            let release = config::release_mode();
            let platform_input = ui.get_platform().to_string();
            let tenant = ui.get_tenant().to_string();
            let username = ui.get_username().to_string();
            let password = ui.get_password().to_string();
            let mut dev_name = ui.get_dev_name().to_string();
            let role = ui.get_role().to_string();
            let previous = state.lock().unwrap().session.as_ref().and_then(|s| {
                let base_matches = if release {
                    true
                } else {
                    config::normalize_base_url(&platform_input)
                        .map(|base| s.platform_url == base)
                        .unwrap_or(false)
                };
                if base_matches && !s.device_uid.is_empty() {
                    Some((
                        s.user.tenant_id,
                        s.device_role.clone(),
                        s.device_uid.clone(),
                    ))
                } else {
                    None
                }
            });

            if dev_name.trim().is_empty() {
                dev_name = hostname::get()
                    .ok()
                    .map(|h| h.to_string_lossy().to_string())
                    .unwrap_or_default();
            }

            let weak2 = weak.clone();
            let state2 = state.clone();
            std::thread::spawn(move || {
                diag::log(format!("登录请求开始 platform={platform_input}"));
                let base = if release {
                    config::DEFAULT_PLATFORM_URL.to_string()
                } else {
                    match config::normalize_base_url(&platform_input) {
                        Ok(v) => v,
                        Err(e) => return finish_login_error(weak2, e.to_string()),
                    }
                };
                match api::login_and_register(
                    &base, &tenant, &username, &password, &dev_name, &role, previous,
                ) {
                    Ok(out) => {
                        diag::log(format!("登录与设备登记成功 uid={}", out.device_uid));
                        let saved = config::get_saved_rules();
                        let mappings = if role == "client" {
                            if saved.rules.is_empty() {
                                vec![MapRule {
                                    host: String::new(),
                                    remote: 8080,
                                    local: "18081".to_string(),
                                }]
                            } else {
                                saved.rules
                            }
                        } else {
                            Vec::new()
                        };
                        let hosts = if role == "server" {
                            saved.hosts
                        } else {
                            Vec::new()
                        };
                        let session = SessionState {
                            platform_url: base.clone(),
                            platform_ws: config::ws_url(&base),
                            user: out.user,
                            device_uid: out.device_uid,
                            device_name: dev_name.clone(),
                            device_role: out.role.clone(),
                            device_token: out.device_token,
                            tenant_name: out.tenant_name,
                            mappings: mappings.clone(),
                            hosts: hosts.clone(),
                        };
                        if let Err(e) = config::save_session(&session) {
                            finish_login_error(weak2.clone(), format!("登录信息保存失败：{e}"));
                            return;
                        }
                        config::save_login_hint(&config::LoginHint {
                            platform: base,
                            tenant: tenant.clone(),
                            user: username.clone(),
                            pass: password.clone(),
                            dev_name: dev_name.clone(),
                            role: role.clone(),
                        });
                        config::save_rules_hint(&mappings, &hosts);

                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = weak2.upgrade() else { return };
                            ui.set_busy(false);
                            {
                                let mut st = state2.lock().unwrap();
                                st.session = Some(session);
                                st.mappings = mappings;
                                st.hosts = hosts;
                                st.logs.clear();
                            }
                            // 不能在这里持有 state 锁：refresh_mappings / append_log 会再次加锁。
                            if let Some(session) = state2.lock().unwrap().session.as_ref() {
                                set_work_fields(&ui, session);
                            }
                            ui.set_page("work".into());
                            ui.set_section("overview".into());
                            ui.set_login_status("".into());
                            ui.set_message("".into());
                            refresh_mappings(&ui, &state2, false);
                            refresh_hosts(&ui, &state2);
                            append_log(&ui, &state2, "登录完成，可以开始连接了");
                        });
                    }
                    Err(e) => {
                        diag::log(format!("登录失败：{e:#}"));
                        let msg = e.to_string();
                        if msg.contains("其他电脑登录") {
                            config::remove_session();
                            state2.lock().unwrap().session = None;
                        }
                        finish_login_error(weak2, msg);
                    }
                }
            });
        });
    }

    // 启动/停止连接。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_toggle_agent(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_message("".into());
            if agent.running.load(std::sync::atomic::Ordering::SeqCst) {
                agent.stop();
                ui.set_running(false);
                ui.set_connected(false);
                ui.set_working(false);
                clear_declared_ports(&ui, &state);
                refresh_mappings(&ui, &state, false);
                return;
            }
            let st = state.lock().unwrap();
            let Some(session) = st.session.clone() else {
                ui.set_message("登录信息已失效，请重新登录".into());
                return;
            };
            let mappings = st.mappings.clone();
            let hosts = st.hosts.clone();
            drop(st);
            match agent.start(&session, &mappings, &hosts) {
                Ok(()) => {
                    ui.set_running(true);
                    ui.set_connected(false);
                    refresh_mappings(&ui, &state, true);
                }
                Err(e) => ui.set_message(user_message(&e)),
            }
        });
    }

    // 检查更新与下载安装均在工作线程执行，结果回到 UI 线程。
    let update_base = {
        let st = state.lock().unwrap();
        st.session
            .as_ref()
            .filter(|s| !s.platform_url.is_empty() && s.platform_url != config::REDACTED_URL)
            .map(|s| s.platform_url.trim_end_matches('/').to_string())
            .unwrap_or_else(|| config::DEFAULT_PLATFORM_URL.to_string())
    };
    #[cfg(debug_assertions)]
    let update_base = std::env::var("LILINK_UPDATE_BASE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(update_base);
    {
        let weak = ui.as_weak();
        let state2 = state.clone();
        let update_base = update_base.clone();
        let run_check = std::rc::Rc::new(move |silent: bool| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_updating() {
                return;
            }
            ui.set_updating(true);
            ui.set_update_silent(silent);
            if !silent {
                ui.set_message_error(true);
                ui.set_message("".into());
            }
            let base = update_base.clone();
            let weak2 = weak.clone();
            let state3 = state2.clone();
            std::thread::spawn(move || {
                let result = update::check(&base);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_updating(false);
                    match result {
                        Ok(info) if info.has_update => {
                            append_log(&ui, &state3, format!("发现新版本 v{}", info.version));
                            ui.set_update_version(info.version.into());
                            ui.set_update_notes(info.notes.into());
                            ui.set_show_update_dialog(true);
                        }
                        Ok(info) => {
                            if !silent {
                                ui.set_message_error(false);
                                ui.set_message(
                                    format!("当前已是最新版本 v{}", info.current_version).into(),
                                );
                            }
                            append_log(
                                &ui,
                                &state3,
                                format!("当前已是最新版本 v{}", info.current_version),
                            );
                        }
                        Err(e) => {
                            diag::log(format!("检查更新失败：{e:#}"));
                            if !silent {
                                ui.set_message(user_message(&e));
                            }
                        }
                    }
                });
            });
        });
        ui.on_check_update({
            let run = run_check.clone();
            move || run(false)
        });
        ui.on_silent_check_update(move || run_check(true));
    }

    {
        let weak = ui.as_weak();
        let agent = agent.clone();
        let state2 = state.clone();
        let base = update_base.clone();
        ui.on_apply_update(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_updating() {
                return;
            }
            ui.set_updating(true);
            ui.set_update_progress(-1);
            ui.set_message("".into());
            let weak2 = weak.clone();
            let agent2 = agent.clone();
            let state3 = state2.clone();
            let base = base.clone();
            let last_percent = std::sync::atomic::AtomicI32::new(-1);
            std::thread::spawn(move || {
                let info = update::check(&base).and_then(|latest| {
                    if latest.has_update {
                        Ok(latest)
                    } else {
                        Err(anyhow::anyhow!("当前已是最新版本"))
                    }
                });
                let prepared = match info {
                    Ok(info) => update::prepare(&base, &info, |downloaded, total| {
                        let percent = if total > 0 {
                            ((downloaded.saturating_mul(100) / total).min(100)) as i32
                        } else {
                            -1
                        };
                        if percent >= 0
                            && percent != last_percent.load(std::sync::atomic::Ordering::Relaxed)
                            && percent % 5 == 0
                        {
                            last_percent.store(percent, std::sync::atomic::Ordering::Relaxed);
                            let weak = weak2.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.set_update_progress(percent);
                                }
                            });
                        }
                    }),
                    Err(e) => Err(e),
                };
                let prepared = match prepared {
                    Ok(p) => p,
                    Err(e) => {
                        finish_update_error(weak2, e);
                        return;
                    }
                };
                // 替换前必须回收连接子进程，避免 Windows 文件占用和新旧进程并存。
                let stopped = agent2.stop_and_wait(std::time::Duration::from_secs(5));
                if !stopped {
                    finish_update_error(weak2, anyhow::anyhow!("连接尚未完全退出，请稍后重试升级"));
                    return;
                }
                let result = update::install(&prepared);
                match result {
                    Ok(()) => {
                        update::request_restart();
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                    }
                    Err(e) => finish_update_error(weak2, e),
                }
                let _ = state3;
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dismiss_update(move || {
            if let Some(ui) = weak.upgrade() {
                if !ui.get_updating() {
                    ui.set_show_update_dialog(false);
                }
            }
        });
    }

    // 新增映射：校验和配置落盘在 UI 线程，可能阻塞的管理请求放到工作线程。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_add_mapping(move |host, remote, local| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            ui.set_message("".into());
            let remote = remote.trim().parse::<i32>().unwrap_or(0);
            let rule = match rules::normalize_rule(&host, remote, &local) {
                Ok(r) => r,
                Err(e) => {
                    ui.set_message(e.to_string().into());
                    return;
                }
            };
            {
                let st = state.lock().unwrap();
                for old in &st.mappings {
                    if rules::same_rule(old, &rule) {
                        ui.set_message(format!("映射 {} 已存在", rules::map_desc(&rule)).into());
                        return;
                    }
                    if rules::normalize_local(&old.local) == rules::normalize_local(&rule.local) {
                        ui.set_message(
                            format!("本地端口 {} 已被映射 {} 占用", rule.local, rules::map_desc(old)).into(),
                        );
                        return;
                    }
                }
            }
            let running = agent.running.load(std::sync::atomic::Ordering::SeqCst);
            ui.set_working(true);
            let weak2 = weak.clone();
            let state2 = state.clone();
            let agent = agent.clone();
            std::thread::spawn(move || {
                if running {
                    let Some((addr, token)) = agent.wait_admin(std::time::Duration::from_secs(5)) else {
                        finish_management_error(weak2, "连接尚未就绪，请稍后重试".to_string());
                        return;
                    };
                    if let Err(e) = api::admin_post(
                        &addr,
                        &token,
                        "/maps",
                        serde_json::json!({"host": rule.host, "remote": rule.remote, "local": rule.local}),
                    ) {
                        finish_management_error(weak2, user_message(&e).to_string());
                        return;
                    }
                }
                let result = (|| -> Result<()> {
                    let mut st = state2.lock().unwrap();
                    st.mappings.retain(|m| !rules::same_rule(m, &rule));
                    st.mappings.push(rule.clone());
                    persist_session(&mut st)?;
                    config::save_rules_hint(&st.mappings, &st.hosts);
                    Ok(())
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_working(false);
                    if let Err(e) = result {
                        ui.set_message(format!("配置保存失败：{}", user_message(&e)).into());
                        return;
                    }
                    refresh_mappings(&ui, &state2, running);
                    ui.set_new_map_host("".into());
                    if running {
                        append_log(&ui, &state2, format!("已开通：{}（当前连接不中断）", rules::map_desc(&rule)));
                    } else {
                        append_log(&ui, &state2, format!("已保存：{}（连接后生效）", rules::map_desc(&rule)));
                    }
                });
            });
        });
    }

    // 编辑映射：把选中行填入表单，保存时复用新增/删除逻辑。
    ui.on_edit_mapping({
        let weak = ui.as_weak();
        let state = state.clone();
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            let rule = {
                let st = state.lock().unwrap();
                st.mappings.get(index.max(0) as usize).cloned()
            };
            let Some(rule) = rule else { return };
            ui.set_message("".into());
            ui.set_new_map_host(rule.host.into());
            ui.set_new_map_remote(rule.remote.to_string().into());
            ui.set_new_map_local(rule.local.into());
            ui.set_editing_map_index(index);
        }
    });
    ui.on_cancel_edit_mapping({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_editing_map_index(-1);
                ui.set_message("".into());
            }
        }
    });
    ui.on_save_mapping({
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        move |index, host, remote, local| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            let old = {
                let st = state.lock().unwrap();
                let Some(old) = st.mappings.get(index.max(0) as usize).cloned() else {
                    ui.set_editing_map_index(-1);
                    return;
                };
                old
            };
            let remote_num = remote.trim().parse::<i32>().unwrap_or(0);
            let rule = match rules::normalize_rule(&host, remote_num, &local) {
                Ok(rule) => rule,
                Err(e) => {
                    ui.set_message(e.to_string().into());
                    return;
                }
            };
            if rules::same_rule(&old, &rule) {
                ui.set_editing_map_index(-1);
                ui.set_message("".into());
                return;
            }
            {
                let st = state.lock().unwrap();
                for other in st.mappings.iter().filter(|m| !rules::same_rule(m, &old)) {
                    if rules::same_rule(other, &rule) {
                        ui.set_message(format!("映射 {} 已存在", rules::map_desc(&rule)).into());
                        return;
                    }
                    if rules::normalize_local(&other.local) == rules::normalize_local(&rule.local) {
                        ui.set_message(
                            format!(
                                "本地端口 {} 已被映射 {} 占用",
                                rule.local,
                                rules::map_desc(other)
                            )
                            .into(),
                        );
                        return;
                    }
                }
            }

            ui.set_message("".into());
            ui.set_working(true);
            let running = agent.running.load(std::sync::atomic::Ordering::SeqCst);
            let weak2 = weak.clone();
            let state2 = state.clone();
            let agent2 = agent.clone();
            std::thread::spawn(move || {
                let management = if running {
                    let Some((addr, token)) = agent2.wait_admin(std::time::Duration::from_secs(5))
                    else {
                        finish_management_error(weak2, "连接尚未就绪，请稍后重试".to_string());
                        return;
                    };
                    Some((addr, token))
                } else {
                    None
                };
                if let Some((addr, token)) = management {
                    // 先删旧规则，再添加新规则；旧规则不存在时无需中断保存。
                    match api::admin_maps(&addr, &token) {
                        Ok(list) => {
                            if let Some(item) = list.iter().find(|m| {
                                rules::same_rule(
                                    &MapRule {
                                        host: m.host.clone(),
                                        remote: m.remote,
                                        local: m.local.clone(),
                                    },
                                    &old,
                                )
                            }) {
                                if let Err(e) = api::admin_delete(
                                    &addr,
                                    &token,
                                    &format!("/maps/{}", item.id),
                                ) {
                                    finish_management_error(weak2, user_message(&e).to_string());
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            finish_management_error(weak2, user_message(&e).to_string());
                            return;
                        }
                    }
                    if let Err(e) = api::admin_post(
                        &addr,
                        &token,
                        "/maps",
                        serde_json::json!({
                            "host": rule.host,
                            "remote": rule.remote,
                            "local": rule.local
                        }),
                    ) {
                        finish_management_error(weak2, user_message(&e).to_string());
                        return;
                    }
                }
                let result = (|| -> Result<()> {
                    let mut st = state2.lock().unwrap();
                    st.mappings.retain(|m| !rules::same_rule(m, &old));
                    if let Some(pos) = st.mappings.iter().position(|m| rules::same_rule(m, &rule)) {
                        st.mappings[pos] = rule.clone();
                    } else {
                        st.mappings.push(rule.clone());
                    }
                    persist_session(&mut st)?;
                    config::save_rules_hint(&st.mappings, &st.hosts);
                    Ok(())
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_working(false);
                    if let Err(e) = result {
                        ui.set_message(format!("配置保存失败：{}", user_message(&e)).into());
                        return;
                    }
                    refresh_mappings(&ui, &state2, running);
                    ui.set_editing_map_index(-1);
                    ui.set_new_map_host("".into());
                    ui.set_message("".into());
                    append_log(
                        &ui,
                        &state2,
                        format!("已修改：{}（{}）", rules::map_desc(&rule), if running { "当前连接已更新" } else { "连接后生效" }),
                    );
                });
            });
        }
    });

    // 删除映射（索引对应界面列表）。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_remove_mapping(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            ui.set_message("".into());
            ui.set_editing_map_index(-1);
            let index = index.max(0) as usize;
            let rule = {
                let st = state.lock().unwrap();
                let Some(rule) = st.mappings.get(index).cloned() else {
                    return;
                };
                rule
            };
            let running = agent.running.load(std::sync::atomic::Ordering::SeqCst);
            ui.set_working(true);
            let weak2 = weak.clone();
            let state2 = state.clone();
            let agent = agent.clone();
            std::thread::spawn(move || {
                if running {
                    let Some((addr, token)) = agent.wait_admin(std::time::Duration::from_secs(5))
                    else {
                        finish_management_error(weak2, "连接尚未就绪，请稍后重试".to_string());
                        return;
                    };
                    match api::admin_maps(&addr, &token) {
                        Ok(list) => {
                            if let Some(item) = list.iter().find(|m| {
                                rules::same_rule(
                                    &MapRule {
                                        host: m.host.clone(),
                                        remote: m.remote,
                                        local: m.local.clone(),
                                    },
                                    &rule,
                                )
                            }) {
                                if let Err(e) =
                                    api::admin_delete(&addr, &token, &format!("/maps/{}", item.id))
                                {
                                    finish_management_error(weak2, user_message(&e).to_string());
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            finish_management_error(weak2, user_message(&e).to_string());
                            return;
                        }
                    }
                }
                let result = (|| -> Result<()> {
                    let mut st = state2.lock().unwrap();
                    st.mappings.retain(|m| !rules::same_rule(m, &rule));
                    persist_session(&mut st)?;
                    config::save_rules_hint(&st.mappings, &st.hosts);
                    Ok(())
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_working(false);
                    if let Err(e) = result {
                        ui.set_message(format!("配置保存失败：{}", user_message(&e)).into());
                        return;
                    }
                    refresh_mappings(&ui, &state2, running);
                    append_log(&ui, &state2, format!("已断开：{}", rules::map_desc(&rule)));
                });
            });
        });
    }

    // 打开本机页面：顶部按钮打开第一条映射，行内“访问”打开对应映射。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let open_by_index = std::rc::Rc::new(move |index: Option<usize>| {
            let Some(ui) = weak.upgrade() else { return };
            let local = {
                let st = state.lock().unwrap();
                let rule = match index {
                    Some(index) => st.mappings.get(index),
                    None => st.mappings.first(),
                };
                rule.map(|m| m.local.clone()).unwrap_or_default()
            };
            let port = local.rsplit(':').next().unwrap_or("");
            let valid = port.parse::<u16>().map(|p| p > 0).unwrap_or(false);
            if !valid {
                ui.set_message("请先添加有效的本机访问端口".into());
                return;
            }
            append_log(&ui, &state, "正在打开本机页面…");
            if let Err(e) = open_local_page(port) {
                diag::log(format!("打开本机页面失败：{e}"));
                ui.set_message("无法打开系统浏览器，请检查默认浏览器设置".into());
            }
        });
        ui.on_open_page({
            let open = open_by_index.clone();
            move || open(None)
        });
        ui.on_open_mapping(move |index| open_by_index(Some(index.max(0) as usize)));
    }

    // 服务端主机白名单。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_add_host(move |host| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            ui.set_message("".into());
            let host = host.trim().to_string();
            if host.eq_ignore_ascii_case("127.0.0.1") {
                ui.set_message("本机 127.0.0.1 默认已允许，无需重复添加".into());
                return;
            }
            if let Err(e) = rules::validate_host_input(&host) {
                ui.set_message(e.to_string().into());
                return;
            }
            if state
                .lock()
                .unwrap()
                .hosts
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&host))
            {
                ui.set_message("该主机已在列表中".into());
                return;
            }
            let running = agent.running.load(std::sync::atomic::Ordering::SeqCst);
            ui.set_working(true);
            let weak2 = weak.clone();
            let state2 = state.clone();
            let agent = agent.clone();
            std::thread::spawn(move || {
                if running {
                    let Some((addr, token)) = agent.wait_admin(std::time::Duration::from_secs(5))
                    else {
                        finish_management_error(weak2, "连接尚未就绪，请稍后重试".to_string());
                        return;
                    };
                    if let Err(e) =
                        api::admin_post(&addr, &token, "/hosts", serde_json::json!({"host": host}))
                    {
                        finish_management_error(weak2, user_message(&e).to_string());
                        return;
                    }
                }
                let result = (|| -> Result<()> {
                    let mut st = state2.lock().unwrap();
                    st.hosts.push(host.clone());
                    persist_session(&mut st)?;
                    let (mappings, hosts) = (st.mappings.clone(), st.hosts.clone());
                    config::save_rules_hint(&mappings, &hosts);
                    Ok(())
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_working(false);
                    if let Err(e) = result {
                        ui.set_message(format!("配置保存失败：{}", user_message(&e)).into());
                        return;
                    }
                    refresh_hosts(&ui, &state2);
                    ui.set_new_host("".into());
                    append_log(&ui, &state2, format!("内网主机 {host} 已保存"));
                });
            });
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_remove_host(move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_working() {
                return;
            }
            ui.set_message("".into());
            let index = index.max(0) as usize;
            let host = {
                let st = state.lock().unwrap();
                let Some(host) = st.hosts.get(index.saturating_sub(1)).cloned() else {
                    return;
                };
                host
            };
            let running = agent.running.load(std::sync::atomic::Ordering::SeqCst);
            ui.set_working(true);
            let weak2 = weak.clone();
            let state2 = state.clone();
            let agent = agent.clone();
            std::thread::spawn(move || {
                if running {
                    let Some((addr, token)) = agent.wait_admin(std::time::Duration::from_secs(5))
                    else {
                        finish_management_error(weak2, "连接尚未就绪，请稍后重试".to_string());
                        return;
                    };
                    let encoded = urlencoding::encode(&host);
                    if let Err(e) = api::admin_delete(&addr, &token, &format!("/hosts/{encoded}")) {
                        finish_management_error(weak2, user_message(&e).to_string());
                        return;
                    }
                }
                let result = (|| -> Result<()> {
                    let mut st = state2.lock().unwrap();
                    st.hosts.retain(|h| !h.eq_ignore_ascii_case(&host));
                    persist_session(&mut st)?;
                    let (mappings, hosts) = (st.mappings.clone(), st.hosts.clone());
                    config::save_rules_hint(&mappings, &hosts);
                    Ok(())
                })();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak2.upgrade() else { return };
                    ui.set_working(false);
                    if let Err(e) = result {
                        ui.set_message(format!("配置保存失败：{}", user_message(&e)).into());
                        return;
                    }
                    refresh_hosts(&ui, &state2);
                    append_log(&ui, &state2, format!("内网主机 {host} 已移除"));
                });
            });
        });
    }

    // 开机自启偏好。
    {
        let weak = ui.as_weak();
        ui.on_set_autostart(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) =
                platform::set_autostart_enabled(on).and_then(|_| config::save_autostart_pref(on))
            {
                ui.set_autostart(!on);
                ui.set_message(format!("开机自启设置失败：{}", e).into());
            } else {
                ui.set_message("".into());
            }
        });
    }

    // 清空当前界面日志；后续连接事件仍会继续显示。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_clear_logs(move || {
            state.lock().unwrap().logs.clear();
            if let Some(ui) = weak.upgrade() {
                ui.set_log_text("".into());
                ui.set_log_revision(ui.get_log_revision().saturating_add(1));
            }
        });
    }

    // 退出登录。
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let agent = agent.clone();
        ui.on_logout(move || {
            agent.stop();
            config::remove_session();
            {
                let mut st = state.lock().unwrap();
                st.session = None;
                st.mappings.clear();
                st.hosts.clear();
                st.declared_ports.clear();
                st.logs.clear();
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_running(false);
                ui.set_connected(false);
                ui.set_page("login".into());
                ui.set_message("".into());
                ui.set_editing_map_index(-1);
                ui.set_declared_ports(ModelRc::new(VecModel::<SharedString>::default()));
                ui.set_log_text("".into());
            }
        });
    }

    // 原生托盘：单击恢复，菜单可显示窗口、启停连接、检查更新和真正退出。
    let tray = AppTray::new()?;
    tray.set_running(ui.get_running());
    tray.set_connected(ui.get_connected());
    {
        let weak = ui.as_weak();
        tray.on_show_window(move || {
            if let Some(ui) = weak.upgrade() {
                show_main_window(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        tray.on_toggle_agent(move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_toggle_agent();
            }
        });
    }
    {
        let weak = ui.as_weak();
        tray.on_check_update(move || {
            let Some(ui) = weak.upgrade() else { return };
            show_main_window(&ui);
            ui.invoke_check_update();
        });
    }
    tray.on_quit_app(|| {
        let _ = slint::quit_event_loop();
    });

    // 连接状态同步到托盘菜单与悬浮提示。
    {
        let ui_weak = ui.as_weak();
        let tray_weak = tray.as_weak();
        ui.on_connection_changed(move || {
            let (Some(ui), Some(tray)) = (ui_weak.upgrade(), tray_weak.upgrade()) else {
                return;
            };
            tray.set_running(ui.get_running());
            tray.set_connected(ui.get_connected());
        });
    }

    // 主题偏好持久化，并同步 Windows 原生标题栏。
    {
        let weak = ui.as_weak();
        ui.on_set_theme(move |light| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_light_theme(light);
            enable_title_bar_theme(&ui, light);
            if let Err(error) = config::save_theme(light) {
                diag::log(format!("保存主题设置失败：{error:#}"));
            }
        });
    }

    ui.on_hide_to_tray({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.window().hide();
            }
        }
    });
    ui.on_quit_app(|| {
        let _ = slint::quit_event_loop();
    });

    // Windows：关闭按钮和 Alt+F4 只隐藏到托盘；macOS 无托盘，隐藏后可从 Dock 恢复。
    ui.window()
        .on_close_requested(|| slint::CloseRequestResponse::HideWindow);

    // winit 窗口在 show/run 后才创建，此时设置标题栏主题并拦截最小化最可靠。
    ui.show()?;
    install_window_behaviors(&ui, wake_event);
    #[cfg(target_os = "macos")]
    {
        let weak = ui.as_weak();
        platform::start_show_wake_listener(move || {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    show_main_window(&ui);
                }
            });
        });
    }
    if autostart_boot {
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(150),
            move || {
                if let Some(ui) = weak.upgrade() {
                    let _ = ui.window().hide();
                }
            },
        );
        std::mem::forget(timer);
        if ui.get_page() == "work" {
            ui.invoke_toggle_agent();
        }
    }
    tray.show()?;
    diag::log("托盘已显示");
    if check_update_boot {
        ui.invoke_check_update();
    } else {
        // 与旧版一致：启动后静默检查；只有发现新版本才打扰用户。
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_secs(8),
            move || {
                if let Some(ui) = weak.upgrade() {
                    if !ui.get_show_update_dialog() && !ui.get_updating() {
                        ui.invoke_silent_check_update();
                    }
                }
            },
        );
        std::mem::forget(timer);
    }
    let result = ui.run();
    diag::log(format!("事件循环已返回 result={}", result.is_ok()));
    platform::signal_show_wake_event();
    // 先立即发出终止，避免进程退出后 Agent 成为孤儿；回收等待放到后台，不拖延新实例接管。
    agent.stop();
    let cleanup_agent = agent.clone();
    std::thread::spawn(move || {
        cleanup_agent.shutdown();
        diag::log("Agent 已停止并回收");
    });
    if update::take_restart_requested() {
        update::spawn_restart();
    }
    result?;
    Ok(())
}

fn finish_login_error(weak: slint::Weak<AppWindow>, message: String) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(false);
            ui.set_login_status("".into());
            ui.set_message(crate::userlog::user_err(&message).into());
        }
    });
}

fn finish_management_error(weak: slint::Weak<AppWindow>, message: String) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_working(false);
            ui.set_message(crate::userlog::user_err(&message).into());
        }
    });
}

fn finish_update_error(weak: slint::Weak<AppWindow>, error: anyhow::Error) {
    diag::log(format!("升级未完成：{error:#}"));
    let message = user_message(&error).to_string();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_updating(false);
            ui.set_update_progress(-1);
            ui.set_show_update_dialog(false);
            ui.set_message_error(true);
            ui.set_message(message.into());
        }
    });
}

fn open_local_page(port: &str) -> std::io::Result<()> {
    let url = format!("http://127.0.0.1:{port}");
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(windows)]
    let program = "rundll32";
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new(program);
        command.args(["url.dll,FileProtocolHandler", &url]);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = std::process::Command::new(program);
        command.arg(&url);
        command
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    // 系统打开命令通常很快退出；后台回收可避免 macOS 留下僵尸进程。
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn show_main_window(ui: &AppWindow) {
    let _ = ui.show();
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use slint::winit_030::WinitWindowAccessor;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetForegroundWindow, ShowWindow, SW_RESTORE,
        };
        ui.window().with_winit_window(|window| {
            if let Ok(handle) = window.window_handle() {
                if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                    let hwnd = handle.hwnd.get() as _;
                    unsafe {
                        ShowWindow(hwnd, SW_RESTORE);
                        SetForegroundWindow(hwnd);
                    }
                }
            }
        });
    }
}

#[cfg(windows)]
fn install_window_behaviors(ui: &AppWindow, wake_event: isize) {
    use slint::winit_030::{winit, EventResult, WinitWindowAccessor};

    enable_title_bar_theme(ui, ui.get_light_theme());
    {
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(120),
            move || {
                if let Some(ui) = weak.upgrade() {
                    enable_title_bar_theme(&ui, ui.get_light_theme());
                }
            },
        );
        std::mem::forget(timer);
    }
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        match event {
            winit::event::WindowEvent::Focused(true) => {
                if let Some(ui) = weak.upgrade() {
                    enable_title_bar_theme(&ui, ui.get_light_theme());
                }
            }
            winit::event::WindowEvent::Resized(_) => {
                if let Some(ui) = weak.upgrade() {
                    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                    let minimized = ui.window().with_winit_window(|window| {
                        let Ok(handle) = window.window_handle() else {
                            return false;
                        };
                        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                            return false;
                        };
                        let hwnd = handle.hwnd.get() as _;
                        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(hwnd) != 0 }
                    }) == Some(true);
                    if minimized {
                        let _ = ui.window().hide();
                    }
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });

    // 独立线程等待第二实例的本机唤醒事件；窗口隐藏时 UI 定时器可能被挂起。
    #[cfg(windows)]
    start_hang_watchdog(&ui);

    #[cfg(windows)]
    if wake_event != 0 {
        let weak = ui.as_weak();
        std::thread::spawn(move || loop {
            if !platform::wait_for_show_wake_event(wake_event) {
                break;
            }
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    show_main_window(&ui);
                }
            });
        });
    }
}

#[cfg(windows)]
fn start_hang_watchdog(ui: &AppWindow) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    let hwnd = ui.window().with_winit_window(|window| {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return None;
        };
        Some(handle.hwnd.get() as isize)
    });
    let Some(hwnd) = hwnd.flatten() else { return };
    std::thread::spawn(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsHungAppWindow;
        let mut hung_since: Option<std::time::Instant> = None;
        let mut last_report = std::time::Instant::now() - std::time::Duration::from_secs(90);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let hung = unsafe { IsHungAppWindow(hwnd as _) != 0 };
            let now = std::time::Instant::now();
            if hung {
                let since = *hung_since.get_or_insert(now);
                if now.duration_since(since) >= std::time::Duration::from_secs(3)
                    && now.duration_since(last_report) >= std::time::Duration::from_secs(90)
                {
                    last_report = now;
                    let path = config::data_dir().join("hang-report.txt");
                    let text = format!(
                        "主窗口已持续无响应约 {:.1} 秒。\n请保留同目录 logs/slint-ui.log 供排查。\n进程号：{}\n",
                        now.duration_since(since).as_secs_f64(),
                        std::process::id()
                    );
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(path, text);
                    diag::log("watchdog: 主窗口持续无响应，已写 hang-report.txt");
                }
            } else if hung_since.take().is_some() {
                diag::log("watchdog: 主窗口已恢复响应");
            }
        }
    });
}

#[cfg(not(windows))]
fn install_window_behaviors(_ui: &AppWindow, _wake_event: isize) {}

#[cfg(windows)]
fn enable_title_bar_theme(ui: &AppWindow, light: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    use windows_sys::Win32::Foundation::{BOOL, COLORREF, HWND};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    };

    ui.window().with_winit_window(|window| {
        if let Ok(handle) = window.window_handle() {
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return;
            };
            let hwnd = handle.hwnd.get() as HWND;
            clear_title_bar_icon(hwnd);
            let dark: BOOL = if light { 0 } else { 1 };
            // COLORREF 为 0x00BBGGRR，与 Theme.window / Theme.title 保持一致。
            let caption: COLORREF = if light { 0x00FBF7F4 } else { 0x0022140B };
            let text: COLORREF = if light { 0x00382414 } else { 0x00FBF4EE };
            unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                    &dark as *const _ as *const _,
                    std::mem::size_of::<BOOL>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CAPTION_COLOR as u32,
                    &caption as *const _ as *const _,
                    std::mem::size_of::<COLORREF>() as u32,
                );
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TEXT_COLOR as u32,
                    &text as *const _ as *const _,
                    std::mem::size_of::<COLORREF>() as u32,
                );
            }
        }
    });
}

#[cfg(windows)]
fn clear_title_bar_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIcon, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE,
        LR_SHARED, WM_SETICON,
    };
    static TRANSPARENT_ICON: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    unsafe {
        // 任务栏和 Alt+Tab 继续使用 exe 中的应用图标。
        let module = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let large = LoadImageW(module, 1u16 as *const u16, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED);
        if !large.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, large as isize);
        }

        // 标题栏小图标直接传 0 会让 Windows 补默认图标；全透明掩码才能隐藏。
        let mut icon = TRANSPARENT_ICON.load(Ordering::Relaxed);
        if icon.is_null() {
            let and_mask = [0xFFu8; 32]; // 16×16、每行 2 字节，全部遮罩
            let xor_mask = [0x00u8; 32];
            icon = CreateIcon(
                std::ptr::null_mut(),
                16,
                16,
                1,
                1,
                and_mask.as_ptr(),
                xor_mask.as_ptr(),
            );
            TRANSPARENT_ICON.store(icon, Ordering::Relaxed);
        }
        if !icon.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as isize);
        }
    }
}

#[cfg(not(windows))]
fn enable_title_bar_theme(_ui: &AppWindow, _light: bool) {}

fn user_message(error: &anyhow::Error) -> SharedString {
    crate::userlog::user_err(&error.to_string()).into()
}

fn persist_session(state: &mut AppState) -> Result<()> {
    if let Some(session) = state.session.as_mut() {
        session.mappings = state.mappings.clone();
        session.hosts = state.hosts.clone();
        config::save_session(session)?;
    }
    Ok(())
}

fn set_work_fields(ui: &AppWindow, session: &SessionState) {
    ui.set_role(session.device_role.clone().into());
    ui.set_device_name(session.device_name.clone().into());
    ui.set_device_uid(session.device_uid.clone().into());
    ui.set_user_name(session.user.username.clone().into());
    let tenant = if !session.tenant_name.trim().is_empty() {
        session.tenant_name.trim().to_string()
    } else if session.user.tenant.is_empty() || session.user.tenant == "platform" {
        "平台管理".to_string()
    } else {
        session.user.tenant.clone()
    };
    ui.set_tenant_name(tenant.into());
}

fn apply_session(ui: &AppWindow, state: &Arc<Mutex<AppState>>, session: SessionState) {
    let mappings = session.mappings.clone();
    let hosts = session.hosts.clone();
    set_work_fields(ui, &session);
    ui.set_page("work".into());
    {
        let mut st = state.lock().unwrap();
        st.session = Some(session);
        st.mappings = mappings;
        st.hosts = hosts;
    }
    refresh_mappings(ui, state, false);
    refresh_hosts(ui, state);
}

fn refresh_mappings(ui: &AppWindow, state: &Arc<Mutex<AppState>>, applied: bool) {
    let st = state.lock().unwrap();
    let items: Vec<MapItem> = st
        .mappings
        .iter()
        .map(|m| MapItem {
            host: m.host.clone().into(),
            remote: m.remote,
            local: m.local.clone().into(),
            applied,
        })
        .collect();
    ui.set_mappings(ModelRc::new(VecModel::from(items)));
}

fn refresh_hosts(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    let st = state.lock().unwrap();
    let mut hosts = vec![SharedString::from("127.0.0.1")];
    hosts.extend(st.hosts.iter().cloned().map(SharedString::from));
    ui.set_hosts(ModelRc::new(VecModel::from(hosts)));
}

fn remember_declared_ports(ui: &AppWindow, state: &Arc<Mutex<AppState>>, line: &str) {
    if !line.contains("可穿透端口") {
        return;
    }
    let re = regex::Regex::new(r"(\d+)\(([^()]*)\)").unwrap();
    let mut changed = false;
    {
        let mut st = state.lock().unwrap();
        for caps in re.captures_iter(line) {
            let Some(port) = caps.get(1).map(|m| m.as_str()) else {
                continue;
            };
            let label = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            let text = if label.is_empty() {
                port.to_string()
            } else {
                format!("{port} · {label}")
            };
            if let Some(old) = st
                .declared_ports
                .iter_mut()
                .find(|p| p.starts_with(&format!("{port} ·")) || *p == port)
            {
                if old != &text {
                    *old = text;
                    changed = true;
                }
            } else if st.declared_ports.len() < 64 {
                st.declared_ports.push(text);
                changed = true;
            }
        }
        if changed {
            ui.set_declared_ports(ModelRc::new(VecModel::from(
                st.declared_ports
                    .iter()
                    .cloned()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            )));
        }
    }
}

fn clear_declared_ports(ui: &AppWindow, state: &Arc<Mutex<AppState>>) {
    state.lock().unwrap().declared_ports.clear();
    ui.set_declared_ports(ModelRc::new(VecModel::<SharedString>::default()));
}

fn append_log(ui: &AppWindow, state: &Arc<Mutex<AppState>>, text: impl AsRef<str>) {
    append_logs(ui, state, [text.as_ref().to_string()]);
}

fn append_logs(
    ui: &AppWindow,
    state: &Arc<Mutex<AppState>>,
    lines: impl IntoIterator<Item = String>,
) {
    let stamp = chrono::Local::now().format("%H:%M:%S").to_string();
    let mut st = state.lock().unwrap();
    for text in lines {
        let clean = userlog::sanitize_server_text(&text);
        st.logs.push(format!("{stamp}  {clean}"));
    }
    if st.logs.len() > 300 {
        let drain = st.logs.len() - 300;
        st.logs.drain(..drain);
    }
    let visible = st
        .logs
        .iter()
        .rev()
        .take(150)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    ui.set_log_text(visible.into());
    let revision = ui.get_log_revision().saturating_add(1);
    ui.set_log_revision(revision);
}
