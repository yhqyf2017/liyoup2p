//! 从 gui-wails/userlog.go 逐规则移植：技术细节不进用户日志。

use regex::Regex;
use std::sync::OnceLock;

struct Rule {
    re: Regex,
    replacement: &'static str,
}

struct Rules {
    noise: Vec<&'static str>,
    agent_prefix: Regex,
    rules: Vec<Rule>,
    url: Regex,
    token: Regex,
    spaces: Regex,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| Rules {
        noise: vec![
            "管理通道已就绪",
            "管理通道启动失败",
            "演示页已启动",
            "STUN 公网探测",
            "打洞目标已就绪",
            "更换套接字",
            "等待对端候选",
        ],
        agent_prefix: Regex::new(r"^\[\d{2}:\d{2}:\d{2}\]\s*(\[[^\]]*\]\s*)?").unwrap(),
        rules: vec![
            Rule {
                re: Regex::new(r"已连接(平台)?信令通道.*").unwrap(),
                replacement: "已连接到服务器",
            },
            Rule {
                re: Regex::new(r"信令通道就绪.*").unwrap(),
                replacement: "已连接到服务器，服务已就绪",
            },
            Rule {
                re: Regex::new(r"信令连接断开.*").unwrap(),
                replacement: "与服务器的连接中断，正在自动重连…",
            },
            Rule {
                re: Regex::new(r"防火墙自愈：.*").unwrap(),
                replacement: "网络连接放行未完成：跨网直连可能不畅，请以管理员身份运行一次本程序",
            },
            Rule {
                re: Regex::new(r"连接平台失败.*").unwrap(),
                replacement: "暂时无法连接服务器，正在重试…",
            },
            Rule {
                re: Regex::new(
                    r"映射 (\S+) 已监听 \S+：本机访问 \S+ 即达服务端内网主机 (\S+) 的端口 (\d+)",
                )
                .unwrap(),
                replacement: "已开通：本机端口 $1 ↔ 服务器内网主机 $2 的 $3 端口",
            },
            Rule {
                re: Regex::new(r"映射 (\S+) 已监听 \S+：本机访问 \S+ 即达服务端端口 (\d+)")
                    .unwrap(),
                replacement: "已开通：本机端口 $1 ↔ 服务器 $2 端口",
            },
            Rule {
                re: Regex::new(r"映射 (\S+) 已监听.*").unwrap(),
                replacement: "已开通：本机端口 $1",
            },
            Rule {
                re: Regex::new(r"映射 (\S+) 已停止监听.*").unwrap(),
                replacement: "已断开：本机端口 $1",
            },
            Rule {
                re: Regex::new(r"映射 (\S+) 入口 \S+ 监听异常.*").unwrap(),
                replacement: "本机端口 $1 无法继续使用（可能已被其他程序占用），可删除后重新添加",
            },
            Rule {
                re: Regex::new(r"本地入口监听失败（映射 (\S+)）：.*").unwrap(),
                replacement: "本机端口 $1 无法使用（可能已被其他程序占用），请更换端口",
            },
            Rule {
                re: Regex::new(r"本地入口 \S+ 已被映射 (\S+) 占用").unwrap(),
                replacement: "该本机端口已被其他映射占用",
            },
            Rule {
                re: Regex::new(r"对端不支持多路复用.*").unwrap(),
                replacement: "对方版本较旧，已自动使用兼容方式连接",
            },
            Rule {
                re: Regex::new(r"直连升级第 \d+ 次尝试未获.*").unwrap(),
                replacement: "正在优化连接线路，稍后自动重试",
            },
            Rule {
                re: Regex::new(r"请求未得到响应.*").unwrap(),
                replacement: "请求超时，请确认服务器与对端设备在线",
            },
            Rule {
                re: Regex::new(r"目标主机未被服务器允许.*").unwrap(),
                replacement: "服务器未允许访问该内网主机，请联系管理员",
            },
            Rule {
                re: Regex::new(r"连接中继失败.*").unwrap(),
                replacement: "线路切换中，正在尝试其他路径…",
            },
            Rule {
                re: Regex::new(r"已连接本地服务 \S+，单连接转发中.*").unwrap(),
                replacement: "已接通服务器上的目标服务",
            },
            Rule {
                re: Regex::new(r"浏览器连接结束.*").unwrap(),
                replacement: "本次访问已结束",
            },
            Rule {
                re: Regex::new(r"^会话 \S+[：:]\s*").unwrap(),
                replacement: "",
            },
        ],
        url: Regex::new(r"\b(?:https?|wss?)://\S+").unwrap(),
        token: Regex::new(r"[（(]?\btoken=\S*?[）)]?").unwrap(),
        spaces: Regex::new(r"[ \t]{2,}").unwrap(),
    })
}

pub fn sanitize_server_text(input: &str) -> String {
    if !crate::config::release_mode() || input.is_empty() {
        return input.to_string();
    }
    let host = crate::config::DEFAULT_PLATFORM_URL
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let bare = host.split(':').next().unwrap_or(host);
    input
        .replace(&format!("https://{host}"), "服务器")
        .replace(&format!("wss://{host}"), "服务器")
        .replace(&format!("http://{host}"), "服务器")
        .replace(&format!("ws://{host}"), "服务器")
        .replace(host, "服务器")
        .replace(bare, "服务器")
}

/// None 表示内部诊断行，不应显示。
pub fn userize_agent_line(line: &str) -> Option<String> {
    let r = rules();
    let mut s = line.trim().to_string();
    if s.is_empty() {
        return None;
    }
    if r.noise.iter().any(|noise| s.contains(noise)) {
        return None;
    }
    s = r.agent_prefix.replace(&s, "").to_string();
    for rule in &r.rules {
        if rule.re.is_match(&s) {
            s = rule.re.replace_all(&s, rule.replacement).to_string();
            break;
        }
    }
    s = r.url.replace_all(&s, "服务器").to_string();
    s = r.token.replace_all(&s, "").to_string();
    s = s
        .replace("Agent", "连接程序")
        .replace("WebSocket", "网络连接")
        .replace("websocket", "网络连接")
        .replace("sha256", "完整性校验");
    s = r.spaces.replace_all(&s, " ").to_string();
    let s = s
        .trim()
        .trim_matches(|c| c == '：' || c == ':' || c == '，' || c == ',')
        .trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

pub fn has_han(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

pub fn friendly_err(error: &str) -> String {
    let m = error.to_lowercase();
    if m.is_empty() {
        return "操作未完成，请稍后重试".to_string();
    }
    if m.contains("no such host")
        || m.contains("lookup ")
        || m.contains("network is unreachable")
        || m.contains("no route to host")
    {
        "无法连接服务器，请检查网络后重试".to_string()
    } else if m.contains("timeout") || m.contains("deadline exceeded") {
        "连接超时，请检查网络后重试".to_string()
    } else if m.contains("refused")
        || m.contains("connection reset")
        || m.contains("broken pipe")
        || m.contains("eof")
    {
        "与服务器的连接已中断，请稍后重试".to_string()
    } else if m.contains("permission denied") || m.contains("access is denied") {
        "权限不足，请以管理员身份运行后重试".to_string()
    } else if m.contains("no space left") || m.contains("disk full") {
        "磁盘空间不足，请清理后重试".to_string()
    } else if m.contains("not found") || m.contains("cannot find") {
        "程序文件不完整，请重新安装".to_string()
    } else {
        "操作未完成，请稍后重试".to_string()
    }
}

pub fn user_err(error: &str) -> String {
    let msg = error.trim();
    if has_han(msg) {
        msg.to_string()
    } else {
        friendly_err(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_internal_lines() {
        for line in [
            "[19:36:44] [Agent·客户端] 管理通道已就绪：http://127.0.0.1:2892（token=0123abcd5678ef90）",
            "[19:36:44] [Agent] 打洞目标已就绪（共 4 个，内网优先）：1.2.3.4:9",
            "[19:36:44] [Agent] STUN 公网探测完成，已取得公网映射候选",
        ] {
            assert!(userize_agent_line(line).is_none(), "{line}");
        }
    }

    #[test]
    fn translates_business_lines() {
        let cases = [
            ("[19:36:44] [Agent·客户端] 已连接平台信令通道 ws://example.invalid/ws", "已连接到服务器"),
            ("[19:36:44] [Agent] 信令连接断开，5 秒后重连", "与服务器的连接中断，正在自动重连…"),
            ("[19:36:44] [Agent·客户端] 映射 8080:18080 已监听 127.0.0.1:18080：本机访问 http://127.0.0.1:18080 即达服务端端口 8080", "已开通：本机端口 8080:18080 ↔ 服务器 8080 端口"),
            ("[19:36:44] [Agent] 映射 8080:18080 已停止监听（入口 127.0.0.1:18080 已关闭）", "已断开：本机端口 8080:18080"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                userize_agent_line(input).as_deref(),
                Some(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn sanitizes_remaining_urls() {
        let got = userize_agent_line("[错误] 请求 https://example.com/api/x 失败").unwrap();
        assert!(!got.contains("http"), "{got}");
    }

    #[test]
    fn translates_english_errors() {
        assert_eq!(user_err("账号或密码错误"), "账号或密码错误");
        let cases = [
            ("dial tcp 1.2.3.4:58894: connectex: No connection could be made because the target machine actively refused it", "与服务器的连接已中断，请稍后重试"),
            ("lookup example.invalid: no such host", "无法连接服务器，请检查网络后重试"),
            ("context deadline exceeded", "连接超时，请检查网络后重试"),
            ("open C:\\ProgramData\\LiYouP2P\\gui.json: access is denied", "权限不足，请以管理员身份运行后重试"),
        ];
        for (input, expected) in cases {
            assert_eq!(user_err(input), expected, "{input}");
        }
    }
}
