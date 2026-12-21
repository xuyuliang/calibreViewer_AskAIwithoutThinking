//! IPv4 优先的 DNS 解析器。
//!
//! 本机 IPv6 不通时，系统解析器会先试 AAAA 记录并一直等到 TCP 超时才回退，
//! 表现为请求卡几十秒。这里解析后优先只保留 IPv4 地址（与原 Python 脚本的
//! `DS_PROXY_IPV4_ONLY` 行为一致），只有在没有 A 记录时才回退到 IPv6。

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::SocketAddr;

#[derive(Debug, Default)]
pub struct Ipv4First;

impl Resolve for Ipv4First {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let resolved = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            let all: Vec<SocketAddr> = resolved.collect();
            let v4: Vec<SocketAddr> = all.iter().copied().filter(|a| a.is_ipv4()).collect();
            let chosen = if v4.is_empty() { all } else { v4 };
            Ok(Box::new(chosen.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolves_localhost_to_ipv4_first() {
        let name: Name = "localhost".parse().unwrap();
        let addrs = Ipv4First.resolve(name).await.expect("resolve localhost");
        let list: Vec<SocketAddr> = addrs.collect();
        assert!(!list.is_empty());
        assert!(list.iter().all(|a| a.is_ipv4()));
    }
}
