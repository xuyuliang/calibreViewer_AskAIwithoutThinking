//! 注入规则：把配置里的规则编译成可复用的匹配器，并对请求做 header / JSON body 改写。
//!
//! 设计要点（对齐原 Python 脚本）：
//! - 匹配用的是「剥离 query、去掉尾部 `/`」的 path，等价于 `path.rstrip("/").endswith(...)`。
//! - body 只在能解析成 JSON object 时才改写；解析失败 / 不是 object → 原字节透传。
//! - 规则按数组顺序依次套用，命中后 `stop=true` 可终止后续规则。

use crate::config::{BodyOps, HeaderOps, Injection};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub struct CompiledRule {
    pub name: String,
    pub enabled: bool,
    /// 已转大写；空 = 所有方法。
    pub methods: Vec<String>,
    pub suffix: Option<String>,
    pub regex: Option<Regex>,
    pub require_body: bool,
    pub body: Option<BodyOps>,
    pub headers: Option<HeaderOps>,
    pub stop: bool,
}

pub struct RuleSet {
    pub rules: Vec<CompiledRule>,
}

impl RuleSet {
    pub fn compile(list: &[Injection]) -> Result<Self, String> {
        let mut rules = Vec::with_capacity(list.len());
        for inj in list {
            if inj.name.trim().is_empty() {
                return Err("injections 里存在空 name".to_string());
            }
            let regex = match &inj.matcher.path_regex {
                Some(r) => Some(
                    Regex::new(r)
                        .map_err(|e| format!("规则 {} 的 path_regex 无效: {e}", inj.name))?,
                ),
                None => None,
            };
            if inj.response.is_some() {
                tracing::warn!(rule = %inj.name, "response 注入尚未实现，已忽略");
            }
            rules.push(CompiledRule {
                name: inj.name.clone(),
                enabled: inj.enabled.unwrap_or(true),
                methods: inj.matcher.methods.iter().map(|m| m.to_uppercase()).collect(),
                suffix: inj.matcher.path_suffix.clone(),
                regex,
                require_body: inj.matcher.require_body,
                body: inj.body.clone(),
                headers: inj.headers.clone(),
                stop: inj.stop,
            });
        }
        Ok(Self { rules })
    }

    /// 逐条套用规则，返回命中的规则名列表。
    pub fn apply(
        &self,
        method: &str,
        path: &str,
        headers: &mut HeaderMap,
        body: &mut Vec<u8>,
    ) -> Vec<String> {
        let mut applied = Vec::new();
        let trimmed = path.trim_end_matches('/');
        let has_body = !body.is_empty();

        for rule in &self.rules {
            if !rule.matches(method, trimmed, has_body) {
                continue;
            }
            if let Some(h) = &rule.headers {
                apply_headers(h, headers);
            }
            if has_body {
                if let Some(b) = &rule.body {
                    apply_body(b, body, &rule.name);
                }
            }
            applied.push(rule.name.clone());
            if rule.stop {
                break;
            }
        }
        applied
    }
}

impl CompiledRule {
    fn matches(&self, method: &str, path_trimmed: &str, has_body: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if self.require_body && !has_body {
            return false;
        }
        if !self.methods.is_empty() && !self.methods.iter().any(|m| m == method) {
            return false;
        }
        if let Some(suffix) = &self.suffix {
            if !path_trimmed.ends_with(suffix.as_str()) {
                return false;
            }
        }
        if let Some(re) = &self.regex {
            if !re.is_match(path_trimmed) {
                return false;
            }
        }
        true
    }
}

fn apply_headers(ops: &HeaderOps, headers: &mut HeaderMap) {
    for name in &ops.remove {
        if let Ok(n) = HeaderName::from_bytes(name.trim().as_bytes()) {
            headers.remove(&n);
        } else {
            tracing::warn!(header = %name, "header remove 名称无效，已跳过");
        }
    }
    for (name, value) in &ops.set {
        match (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            (Ok(n), Ok(v)) => {
                headers.insert(n, v);
            }
            _ => tracing::warn!(header = %name, "header set 无效（名称或值含非法字节），已跳过"),
        }
    }
}

fn apply_body(ops: &BodyOps, body: &mut Vec<u8>, rule_name: &str) {
    let require_object = ops.require_json_object.unwrap_or(true);
    let overwrite = ops.overwrite.unwrap_or(true);

    let mut value: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(rule = %rule_name, error = %e, "请求体不是合法 JSON，body 注入跳过（原样透传）");
            return;
        }
    };

    if !value.is_object() {
        if require_object {
            tracing::debug!(rule = %rule_name, "请求体不是 JSON object，body 注入跳过（原样透传）");
        }
        return;
    }

    if !ops.set.is_empty() {
        if let Some(obj) = value.as_object_mut() {
            merge_map(obj, &ops.set, overwrite);
        }
    }
    for path in &ops.remove {
        remove_path(&mut value, path);
    }

    match serde_json::to_vec(&value) {
        Ok(bytes) => *body = bytes,
        Err(e) => tracing::warn!(rule = %rule_name, error = %e, "注入后序列化失败，保留原 body"),
    }
}

/// 递归深合并：`overwrite=false` 时只补缺失的键。
fn merge_map(dst: &mut Map<String, Value>, src: &BTreeMap<String, Value>, overwrite: bool) {
    for (k, v) in src {
        match (dst.get_mut(k), v) {
            (Some(Value::Object(d)), Value::Object(s)) => {
                let s: Map<String, Value> = s.clone();
                merge_map(d, &s.into_iter().collect(), overwrite);
            }
            (Some(_), _) if !overwrite => {}
            _ => {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
}

/// 按点分路径删除键，如 `thinking.budget_tokens`。
fn remove_path(value: &mut Value, path: &str) {
    let parts: Vec<&str> = path.split('.').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    let mut cur = value;
    for part in &parts[..parts.len() - 1] {
        match cur.get_mut(*part) {
            Some(next) => cur = next,
            None => return,
        }
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.remove(parts[parts.len() - 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use serde_json::json;

    fn rules(cfg: &Config) -> RuleSet {
        RuleSet::compile(&cfg.injections).unwrap()
    }

    fn headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("content-type", HeaderValue::from_static("application/json"));
        h
    }

    #[test]
    fn default_rule_injects_thinking() {
        let cfg = Config::default();
        let mut body = r#"{"model":"x","messages":[{"role":"user","content":"中文"}]}"#
            .as_bytes()
            .to_vec();
        let mut h = headers();
        let hit = rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        assert_eq!(hit, vec!["disable-thinking".to_string()]);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["thinking"], json!({"type": "disabled"}));
        // 中文保持原样（不转 \uXXXX）
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("中文"));
    }

    #[test]
    fn default_rule_matches_query_and_trailing_slash() {
        let cfg = Config::default();
        let mut body = br#"{"a":1}"#.to_vec();
        let mut h = headers();
        let hit = rules(&cfg).apply("POST", "/chat/completions/", &mut h, &mut body);
        assert_eq!(hit.len(), 1);
    }

    #[test]
    fn default_rule_ignores_other_paths() {
        let cfg = Config::default();
        let mut body = br#"{"a":1}"#.to_vec();
        let mut h = headers();
        assert!(rules(&cfg).apply("POST", "/v1/completions", &mut h, &mut body).is_empty());
        assert!(rules(&cfg).apply("GET", "/v1/chat/completions", &mut h, &mut body).is_empty());
        let mut empty = Vec::new();
        assert!(rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut empty).is_empty());
    }

    #[test]
    fn invalid_json_passes_through_untouched() {
        let cfg = Config::default();
        let raw = b"{not json".to_vec();
        let mut body = raw.clone();
        let mut h = headers();
        assert_eq!(rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body).len(), 1);
        assert_eq!(body, raw);
    }

    #[test]
    fn non_object_json_passes_through_untouched() {
        let cfg = Config::default();
        let raw = b"[1,2,3]".to_vec();
        let mut body = raw.clone();
        let mut h = headers();
        rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        assert_eq!(body, raw);
    }

    #[test]
    fn overwrite_false_keeps_client_value() {
        let mut cfg = Config::default();
        cfg.injections[0].body.as_mut().unwrap().overwrite = Some(false);
        let mut body = br#"{"thinking":{"type":"enabled"}}"#.to_vec();
        let mut h = headers();
        rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["thinking"]["type"], json!("enabled"));
    }

    #[test]
    fn remove_dotted_path_works() {
        let mut cfg = Config::default();
        let b = cfg.injections[0].body.as_mut().unwrap();
        b.remove = vec!["reasoning_effort".into(), "thinking.budget_tokens".into()];
        let mut body = br#"{"reasoning_effort":"high","thinking":{"type":"enabled","budget_tokens":1024}}"#.to_vec();
        let mut h = headers();
        rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(v.get("reasoning_effort").is_none());
        assert!(v["thinking"].get("budget_tokens").is_none());
        assert_eq!(v["thinking"]["type"], json!("disabled"));
    }

    #[test]
    fn header_ops_set_and_remove() {
        let mut cfg = Config::default();
        cfg.injections[0].headers = Some(HeaderOps {
            set: BTreeMap::from([("authorization".to_string(), "Bearer sk-test".to_string())]),
            remove: vec!["content-type".to_string()],
        });
        let mut h = headers();
        let mut body = br#"{"a":1}"#.to_vec();
        rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        assert_eq!(h.get("authorization").unwrap(), "Bearer sk-test");
        assert!(h.get("content-type").is_none());
    }

    #[test]
    fn stop_halts_following_rules() {
        let mut cfg = Config::default();
        let mut second = Injection::disable_thinking();
        second.name = "second".into();
        second.body = Some(BodyOps {
            set: BTreeMap::from([("second".to_string(), json!(true))]),
            ..Default::default()
        });
        cfg.injections[0].stop = true;
        cfg.injections.push(second);
        let mut body = br#"{"a":1}"#.to_vec();
        let mut h = headers();
        let hit = rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body);
        assert_eq!(hit, vec!["disable-thinking".to_string()]);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(v.get("second").is_none());
    }

    #[test]
    fn regex_match_works() {
        let mut cfg = Config::default();
        cfg.injections[0].matcher.path_suffix = None;
        cfg.injections[0].matcher.path_regex = Some(r"^/v\d+/(chat/)?completions$".into());
        let mut body = br#"{"a":1}"#.to_vec();
        let mut h = headers();
        assert_eq!(rules(&cfg).apply("POST", "/v1/chat/completions", &mut h, &mut body).len(), 1);
        assert!(rules(&cfg).apply("POST", "/v1/embeddings", &mut h, &mut body).is_empty());
    }
}
