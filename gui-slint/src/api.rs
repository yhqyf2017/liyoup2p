//! 平台登录、设备注册与 Agent 本机管理 API。

use crate::config::UserInfo;
use anyhow::{bail, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const CODE_KICKED: i64 = 4016;

#[derive(Debug, Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Envelope<T> {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct LoginData {
    access_token: String,
    user: UserInfo,
}

#[derive(Debug, Deserialize)]
struct DeviceData {
    device_uid: String,
    #[serde(default)]
    role: String,
    device_token: String,
}

pub struct LoginOutput {
    pub user: UserInfo,
    pub device_uid: String,
    pub role: String,
    pub device_token: String,
    pub tenant_name: String,
}

fn agent_http() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build()
}

pub fn login_and_register(
    base: &str,
    tenant: &str,
    user: &str,
    pass: &str,
    dev_name: &str,
    role: &str,
    previous: Option<(i64, String, String)>,
) -> Result<LoginOutput> {
    if user.is_empty() || pass.is_empty() {
        bail!("账号和密码不能为空");
    }
    if role != "server" && role != "client" {
        bail!("请先选择设备角色");
    }
    let http = agent_http();
    let env: Envelope<LoginData> = post_json(
        &http,
        &format!("{base}/api/auth/login"),
        json!({"username": user, "password": pass, "tenant": tenant, "client_type": "pc"}),
        None,
        true,
    )?;
    if env.code != 0 {
        if env.code == CODE_KICKED {
            bail!("账号已在其他电脑登录，本机登录已失效，请重新登录");
        }
        bail!("{}", env.msg);
    }
    let login = env
        .data
        .ok_or_else(|| anyhow::anyhow!("登录未完成，请稍后重试"))?;
    let reuse_uid = previous
        .as_ref()
        .filter(|(old_tenant, old_role, _)| *old_tenant == login.user.tenant_id && old_role == role)
        .map(|(_, _, uid)| uid.as_str())
        .unwrap_or("");

    let env: Envelope<DeviceData> = post_json(
        &http,
        &format!("{base}/api/devices/register"),
        json!({
            "name": dev_name,
            "role": role,
            "tenant_id": login.user.tenant_id,
            "device_uid": reuse_uid,
        }),
        Some(&login.access_token),
        true,
    )?;
    if env.code != 0 {
        if env.code == CODE_KICKED {
            bail!("账号已在其他电脑登录，本机登录已失效，请重新登录");
        }
        bail!("注册设备失败：{}", env.msg);
    }
    let dev = env
        .data
        .ok_or_else(|| anyhow::anyhow!("设备登记未完成，请稍后重试"))?;
    let tenant_name =
        fetch_tenant_name(&http, base, &login.access_token).unwrap_or_else(|_| String::new());
    Ok(LoginOutput {
        user: login.user,
        device_uid: dev.device_uid,
        role: if dev.role.is_empty() {
            role.to_string()
        } else {
            dev.role
        },
        device_token: dev.device_token,
        tenant_name,
    })
}

#[derive(Debug, Deserialize)]
struct MeData {
    #[serde(default)]
    tenant_name: String,
}

pub fn fetch_tenant_name(http: &ureq::Agent, base: &str, token: &str) -> Result<String> {
    let env: Envelope<MeData> = get_json(http, &format!("{base}/api/me"), Some(token), true)?;
    if env.code != 0 {
        bail!("{}", env.msg);
    }
    Ok(env.data.map(|d| d.tenant_name).unwrap_or_default())
}

fn get_json<T: DeserializeOwned>(
    http: &ureq::Agent,
    url: &str,
    token: Option<&str>,
    platform: bool,
) -> Result<Envelope<T>> {
    let mut req = http.get(url);
    if let Some(token) = token {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            if let Ok(env) = r.into_json::<Envelope<T>>() {
                if env.code != 0 {
                    bail!("{}", env.msg);
                }
            }
            crate::diag::log(format!("GET 请求返回异常状态码：{code}"));
            bail!(if platform {
                "服务器暂时无法响应，请稍后重试"
            } else {
                "连接尚未就绪，请稍后重试"
            });
        }
        Err(ureq::Error::Transport(e)) => {
            if platform {
                bail!(
                    "无法连接平台：{}",
                    crate::userlog::friendly_err(&e.to_string())
                );
            }
            bail!("管理通道请求失败");
        }
    };
    response
        .into_json()
        .map_err(|_| anyhow::anyhow!("平台响应解析失败，请稍后重试"))
}

fn post_json<T: DeserializeOwned>(
    http: &ureq::Agent,
    url: &str,
    body: Value,
    token: Option<&str>,
    platform: bool,
) -> Result<Envelope<T>> {
    let mut req = http.post(url).set("Content-Type", "application/json");
    if let Some(token) = token {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match req.send_json(body) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            // 平台即使返回 401/403，也可能携带统一业务结构（例如被挤下线码）。
            if let Ok(env) = r.into_json::<Envelope<T>>() {
                if env.code != 0 {
                    if env.code == CODE_KICKED {
                        bail!("账号已在其他电脑登录，本机登录已失效，请重新登录");
                    }
                    bail!("{}", env.msg);
                }
            }
            crate::diag::log(format!("POST 请求返回异常状态码：{code}"));
            if platform {
                bail!("服务器暂时无法响应，请稍后重试");
            }
            bail!("连接尚未就绪，请稍后重试");
        }
        Err(ureq::Error::Transport(e)) => {
            if platform {
                let raw = e.to_string();
                crate::diag::log(format!("平台网络请求失败 url={url}：{raw}"));
                bail!("无法连接平台：{}", crate::userlog::friendly_err(&raw));
            }
            bail!("管理通道请求失败");
        }
    };
    let env: Envelope<T> = response.into_json().map_err(|_| {
        if platform {
            anyhow::anyhow!("平台响应解析失败，请稍后重试")
        } else {
            anyhow::anyhow!("连接信息异常，请重新连接")
        }
    })?;
    Ok(env)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminMapItem {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub remote: i32,
    #[serde(default)]
    pub local: String,
}

fn admin_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build()
}

pub fn admin_post(addr: &str, token: &str, path: &str, body: Value) -> Result<()> {
    let http = admin_agent();
    let env: Envelope<Value> = post_json(
        &http,
        &format!("http://{addr}{path}"),
        body,
        Some(token),
        false,
    )?;
    if env.code != 0 {
        bail!(
            "{}",
            if env.msg.is_empty() {
                "操作未完成".to_string()
            } else {
                env.msg
            }
        );
    }
    Ok(())
}

pub fn admin_delete(addr: &str, token: &str, path: &str) -> Result<()> {
    let response = admin_agent()
        .delete(&format!("http://{addr}{path}"))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
    match response {
        Ok(r) => {
            let env: Envelope<Value> = r.into_json().unwrap_or(Envelope {
                code: -1,
                msg: "连接信息异常，请重新连接".to_string(),
                data: None,
            });
            if env.code != 0 {
                bail!("{}", env.msg);
            }
            Ok(())
        }
        Err(ureq::Error::Status(code, r)) => {
            let env: Option<Envelope<Value>> = r.into_json().ok();
            if let Some(env) = env {
                if !env.msg.is_empty() {
                    bail!("{}", env.msg);
                }
            }
            crate::diag::log(format!("删除管理项返回异常状态码：{code}"));
            bail!("操作尚未完成，请稍后重试")
        }
        Err(_) => bail!("管理通道请求失败"),
    }
}

pub fn admin_maps(addr: &str, token: &str) -> Result<Vec<AdminMapItem>> {
    let response = admin_agent()
        .get(&format!("http://{addr}/maps"))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
    match response {
        Ok(r) => {
            let env: Envelope<Vec<AdminMapItem>> = r
                .into_json()
                .map_err(|_| anyhow::anyhow!("连接信息异常，请重新连接"))?;
            if env.code != 0 {
                bail!("{}", env.msg);
            }
            Ok(env.data.unwrap_or_default())
        }
        Err(_) => bail!("管理通道请求失败"),
    }
}
