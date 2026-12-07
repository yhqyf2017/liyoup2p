//! 映射规则校验，保持与 gui-wails/app.go 相同的判定。

use crate::config::MapRule;
use anyhow::{bail, Result};
use std::net::IpAddr;

pub fn is_host_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

pub fn validate_host_input(input: &str) -> Result<()> {
    let mut h = input.trim().to_string();
    if h.ends_with('.') {
        h.pop();
    }
    if h.is_empty() {
        bail!("主机不能为空");
    }
    if h.len() > 253 {
        bail!("主机名过长（超过 253 字符）");
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        if ip.is_unspecified() {
            bail!("不允许 0.0.0.0 / :: 等未指定地址");
        }
        return Ok(());
    }
    if h.contains(':') {
        bail!("格式非法：含冒号但不是合法 IPv6 地址");
    }
    if h.contains([
        '*', '/', '\\', '?', '%', '!', '$', '@', '#', '^', '&', '|', '+', '=', '[', ']', '(', ')',
        '{', '}', '\'', '"', ' ', '\t',
    ]) {
        bail!("仅支持精确 IP 或主机名，不允许通配或网段写法（如 192.168.5.*）");
    }
    for label in h.split('.') {
        if label.is_empty() || label.len() > 63 {
            bail!("主机名 {h:?} 非法");
        }
        let bytes = label.as_bytes();
        if !is_host_alnum(bytes[0]) || !is_host_alnum(bytes[bytes.len() - 1]) {
            bail!("主机名 {h:?} 非法：须以字母数字开头与结尾");
        }
        for b in bytes {
            if !is_host_alnum(*b) && *b != b'-' && *b != b'_' {
                bail!("主机名含非法字符 {:?}", *b as char);
            }
        }
    }
    Ok(())
}

pub fn normalize_rule(host: &str, remote: i32, local: &str) -> Result<MapRule> {
    let host = host.trim().to_string();
    if !host.is_empty() {
        validate_host_input(&host).map_err(|e| anyhow::anyhow!("目标主机 {host:?}：{e}"))?;
    }
    if !(1..=65535).contains(&remote) {
        bail!("远端端口 {remote} 非法（1-65535）");
    }
    let local = local.trim().to_string();
    if local.is_empty() {
        bail!("本地监听端口不能为空");
    }
    if !local.contains(':') {
        let p = local.parse::<i32>().unwrap_or(0);
        if !(1..=65535).contains(&p) {
            bail!("本地端口 {local:?} 非法（1-65535）");
        }
    }
    Ok(MapRule {
        host,
        remote,
        local,
    })
}

pub fn normalize_local(local: &str) -> String {
    let local = local.trim();
    if local.contains(':') {
        local.to_string()
    } else {
        format!("127.0.0.1:{local}")
    }
}

pub fn same_rule(a: &MapRule, b: &MapRule) -> bool {
    a.remote == b.remote
        && a.host.trim().eq_ignore_ascii_case(b.host.trim())
        && normalize_local(&a.local) == normalize_local(&b.local)
}

pub fn map_desc(rule: &MapRule) -> String {
    if rule.host.is_empty() {
        format!("{}:{}", rule.remote, rule.local)
    } else {
        format!("{}:{}:{}", rule.host, rule.remote, rule.local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_validation_matches_wails() {
        let r = normalize_rule("", 9123, "19123").unwrap();
        assert_eq!(r.remote, 9123);
        assert_eq!(r.local, "19123");
        assert!(r.host.is_empty());
        let r = normalize_rule("192.168.5.20", 9123, "19123").unwrap();
        assert_eq!(r.host, "192.168.5.20");

        for (host, remote, local) in [
            ("", 0, "80"),
            ("", 70000, "80"),
            ("", 80, ""),
            ("", 80, "abc"),
            ("", 80, "0"),
            ("", 80, "70000"),
            ("0.0.0.0", 80, "18080"),
            ("192.168.5.*", 80, "18080"),
            ("192.168.5.0/24", 80, "18080"),
            ("bad host!", 80, "18080"),
        ] {
            assert!(
                normalize_rule(host, remote, local).is_err(),
                "{host} {remote} {local}"
            );
        }
    }

    #[test]
    fn local_normalization_matches_wails() {
        assert_eq!(normalize_local("19123"), "127.0.0.1:19123");
        assert_eq!(normalize_local("127.0.0.1:19123"), "127.0.0.1:19123");
        assert_eq!(normalize_local(" 19123 "), "127.0.0.1:19123");
    }

    #[test]
    fn same_rule_ignores_host_case_and_local_prefix() {
        let a = MapRule {
            host: "ERP.local".into(),
            remote: 8080,
            local: "18080".into(),
        };
        let b = MapRule {
            host: "erp.local".into(),
            remote: 8080,
            local: "127.0.0.1:18080".into(),
        };
        assert!(same_rule(&a, &b));
    }
}
