//! 配置结构、默认值生成、环境变量覆盖与热重载加载。
//!
//! 配置文件位置：`%APPDATA%\ds-proxy-rs\config.json`（可用 `--config` 覆盖）。
//! 所有字段都带默认值，缺字段不会导致解析失败。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// 应用数据目录名（`%APPDATA%\<APP_DIR>`）。
pub const APP_DIR: &str = "ds-proxy-rs";

// ---------------------------------------------------------------------------
// 顶层结构
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: Listen,
    /// 上游根地址，末尾 `/` 会被剥掉。
    pub upstream: String,
    pub network: Network,
    pub proxy: ProxyCfg,
    /// 注入规则，按数组顺序依次套用。
    pub injections: Vec<Injection>,
    pub log: Log,
    pub runtime: RuntimeCfg,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: Listen::default(),
            upstream: "https://tokenhub.tencentmaas.com".to_string(),
            network: Network::default(),
            proxy: ProxyCfg::default(),
            injections: vec![Injection::disable_thinking()],
            log: Log::default(),
            runtime: RuntimeCfg::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Listen {
    pub host: String,
    pub port: u16,
}

impl Default for Listen {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 18080,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Network {
    /// 只解析 IPv4（对齐原 Python 脚本的 `DS_PROXY_IPV4_ONLY`）。
    pub ipv4_only: bool,
    pub connect_timeout_secs: u64,
    /// 等待上游响应头的时间上限（SSE 长连接只受 idle 超时约束）。
    pub response_head_timeout_secs: u64,
    /// 响应体相邻两块之间允许的最大间隔。
    pub stream_idle_timeout_secs: u64,
    /// 请求体上限，超限返回 413。
    pub max_body_bytes: usize,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            ipv4_only: true,
            connect_timeout_secs: 10,
            response_head_timeout_secs: 120,
            stream_idle_timeout_secs: 300,
            max_body_bytes: 32 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyCfg {
    /// 转发前从请求里剔除的头（大小写不敏感）。
    pub strip_request_headers: Vec<String>,
    /// 转发前从响应里剔除的头（大小写不敏感）。
    pub strip_response_headers: Vec<String>,
    /// 保留上游给出的 `content-length`，避免与 `transfer-encoding` 冲突。
    pub preserve_upstream_content_length: bool,
}

impl Default for ProxyCfg {
    fn default() -> Self {
        Self {
            strip_request_headers: default_strip(true),
            strip_response_headers: default_strip(true),
            preserve_upstream_content_length: true,
        }
    }
}

/// hop-by-hop 头 + `host` / `content-length`。
pub fn default_strip(include_length: bool) -> Vec<String> {
    let mut v: Vec<String> = [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailers",
        "transfer-encoding",
        "upgrade",
        "host",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if include_length {
        v.push("content-length".to_string());
    }
    v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Log {
    pub file: String,
    pub level: String,
    pub max_bytes: u64,
    /// 保留的历史文件个数（`proxy.log.1` … `proxy.log.N`）。
    pub keep: usize,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            // 相对路径基于 exe 所在目录解析，即 <exe目录>\log\proxy.log
            file: "log\\proxy.log".to_string(),
            level: "info".to_string(),
            // 单文件 10 MiB；配合 keep=1，磁盘占用硬上限约 20 MiB
            max_bytes: 10 * 1024 * 1024,
            keep: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeCfg {
    pub worker_threads: usize,
}

impl Default for RuntimeCfg {
    fn default() -> Self {
        Self { worker_threads: 2 }
    }
}

// ---------------------------------------------------------------------------
// 注入规则
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Injection {
    pub name: String,
    /// 缺省视为启用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(rename = "match")]
    pub matcher: Matcher,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<BodyOps>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HeaderOps>,
    /// 命中后是否终止后续规则。
    pub stop: bool,
    /// 预留：响应侧注入，v1 只解析不执行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<serde_json::Value>,
}

impl Injection {
    /// 默认规则：关闭思考模式（等价原 Python 脚本的硬编码行为）。
    pub fn disable_thinking() -> Self {
        Self {
            name: "disable-thinking".to_string(),
            enabled: Some(true),
            matcher: Matcher {
                methods: vec!["POST".to_string()],
                path_suffix: Some("/chat/completions".to_string()),
                path_regex: None,
                require_body: true,
            },
            body: Some(BodyOps {
                require_json_object: Some(true),
                overwrite: Some(true),
                set: BTreeMap::from([(
                    "thinking".to_string(),
                    serde_json::json!({ "type": "disabled" }),
                )]),
                remove: Vec::new(),
            }),
            headers: None,
            stop: false,
            response: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Matcher {
    /// 空 = 所有方法。
    pub methods: Vec<String>,
    /// 剥离 query、去掉尾部 `/` 后做 `ends_with` 判断；空 = 全匹配。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_suffix: Option<String>,
    /// 与 `path_suffix` 二选一。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_regex: Option<String>,
    /// true 时空 body 不套用该规则。
    pub require_body: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BodyOps {
    /// 缺省 true：要求 body 是 JSON object，否则跳过该规则的 body 部分。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_json_object: Option<bool>,
    /// 缺省 true：覆盖同名键；false 时只补缺失的键。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overwrite: Option<bool>,
    pub set: BTreeMap<String, serde_json::Value>,
    /// 点分路径，如 `["reasoning_effort", "thinking.budget_tokens"]`。
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HeaderOps {
    pub set: BTreeMap<String, String>,
    pub remove: Vec<String>,
}

// ---------------------------------------------------------------------------
// 加载 / 校验 / 落盘
// ---------------------------------------------------------------------------

impl Config {
    pub fn listen_addr(&self) -> Result<SocketAddr, String> {
        let host = self.listen.host.trim();
        let host = if host.eq_ignore_ascii_case("localhost") {
            "127.0.0.1"
        } else {
            host
        };
        format!("{host}:{}", self.listen.port)
            .parse::<SocketAddr>()
            .map_err(|e| format!("listen 地址无效 ({}:{}): {e}", host, self.listen.port))
    }

    /// 上游根地址（去掉末尾所有 `/`）。
    pub fn upstream_trimmed(&self) -> &str {
        self.upstream.trim_end_matches('/')
    }

    /// 日志文件绝对路径：`%VAR%` 先展开；相对路径基于 exe 所在目录（不是进程 CWD，
    /// 因为从快捷方式/Run 键启动时 CWD 可能是 system32）。
    pub fn log_file_path(&self) -> PathBuf {
        let expanded = expand_env(&self.log.file);
        let path = PathBuf::from(expanded);
        if path.is_absolute() {
            path
        } else {
            exe_dir().join(path)
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        reqwest::Url::parse(self.upstream_trimmed())
            .map_err(|e| format!("upstream 不是合法 URL: {e}"))?;
        if !(self.upstream.starts_with("http://") || self.upstream.starts_with("https://")) {
            return Err("upstream 必须以 http:// 或 https:// 开头".to_string());
        }
        self.listen_addr()?;
        if self.network.connect_timeout_secs == 0 {
            return Err("network.connect_timeout_secs 不能为 0".to_string());
        }
        if self.network.response_head_timeout_secs == 0 {
            return Err("network.response_head_timeout_secs 不能为 0".to_string());
        }
        if self.network.stream_idle_timeout_secs == 0 {
            return Err("network.stream_idle_timeout_secs 不能为 0".to_string());
        }
        if self.network.max_body_bytes == 0 {
            return Err("network.max_body_bytes 不能为 0".to_string());
        }
        if self.runtime.worker_threads == 0 {
            return Err("runtime.worker_threads 不能为 0".to_string());
        }
        for rule in &self.injections {
            if rule.name.trim().is_empty() {
                return Err("injections 里存在空 name".to_string());
            }
            if let Some(re) = &rule.matcher.path_regex {
                regex::Regex::new(re)
                    .map_err(|e| format!("规则 {} 的 path_regex 无效: {e}", rule.name))?;
            }
        }
        Ok(())
    }

    /// 环境变量覆盖（优先级最高，兼容旧 Python 脚本）。
    pub fn apply_env(&mut self) {
        if let Ok(v) = std::env::var("DS_PROXY_UPSTREAM") {
            if !v.trim().is_empty() {
                self.upstream = v.trim().to_string();
            }
        }
        if let Ok(v) = std::env::var("DS_PROXY_PORT") {
            if let Ok(p) = v.trim().parse::<u16>() {
                self.listen.port = p;
            }
        }
        if let Ok(v) = std::env::var("DS_PROXY_IPV4_ONLY") {
            self.network.ipv4_only = v.trim() != "0";
        }
    }
}

/// 默认配置路径：`%APPDATA%\ds-proxy-rs\config.json`。
pub fn default_config_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join(APP_DIR).join("config.json");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

/// 首次运行生成默认配置；否则读取并校验。
pub fn load_or_create(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        let mut cfg = Config::default();
        cfg.apply_env();
        cfg.validate()?;
        write_config(path, &cfg)?;
        return Ok(cfg);
    }
    load(path)
}

pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取配置 {} 失败: {e}", path.display()))?;
    let mut cfg: Config = serde_json::from_str(&text)
        .map_err(|e| format!("配置 {} JSON 解析失败: {e}", path.display()))?;
    cfg.apply_env();
    cfg.validate()?;
    Ok(cfg)
}

pub fn write_config(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("创建目录 {} 失败: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    std::fs::write(path, text + "\n")
        .map_err(|e| format!("写入配置 {} 失败: {e}", path.display()))
}

/// 可执行文件所在目录（相对路径的基准；取不到时退回当前目录）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 展开 `%VAR%` 形式的环境变量。
pub fn expand_env(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(rel) = chars[i + 1..].iter().position(|c| *c == '%') {
                let name: String = chars[i + 1..i + 1 + rel].iter().collect();
                if !name.is_empty() {
                    if let Ok(v) = std::env::var(&name) {
                        out.push_str(&v);
                        i += rel + 2;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_log_file_is_relative_to_exe_dir() {
        let cfg = Config::default();
        assert_eq!(cfg.log.file, "log\\proxy.log");
        let p = cfg.log_file_path();
        assert!(p.is_absolute(), "解析后应为绝对路径: {}", p.display());
        assert_eq!(p, exe_dir().join("log").join("proxy.log"));
    }

    #[test]
    fn absolute_log_file_is_used_as_is() {
        let mut cfg = Config::default();
        cfg.log.file = "C:\\temp\\my.log".to_string();
        assert_eq!(cfg.log_file_path(), PathBuf::from("C:\\temp\\my.log"));
    }

    #[test]
    fn env_vars_expand_in_log_file() {
        let mut cfg = Config::default();
        cfg.log.file = "%APPDATA%\\ds-proxy-rs\\logs\\proxy.log".to_string();
        let p = cfg.log_file_path();
        assert!(p.is_absolute());
        assert!(p.ends_with("ds-proxy-rs\\logs\\proxy.log"));
    }

    #[test]
    fn default_log_cap_is_10_mib_per_file() {
        let cfg = Config::default();
        assert_eq!(cfg.log.max_bytes, 10 * 1024 * 1024);
        assert_eq!(cfg.log.keep, 1);
    }
}
