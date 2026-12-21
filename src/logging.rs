//! 日志：写本地文件（按大小轮转），或 headless 模式下写 stderr。
//!
//! `tracing-appender` 只支持按时间轮转，这里用一个很小的 `Write` 包装实现
//! `log.max_bytes` 触发轮转，保留 `log.keep` 份历史（`proxy.log.1` …）。

use crate::config::{Config, Log as LogCfg};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::filter::LevelFilter;

struct Rotating {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
    keep: usize,
}

fn suffixed(path: &Path, i: usize) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "proxy.log".to_string());
    path.with_file_name(format!("{name}.{i}"))
}

impl Rotating {
    fn open(path: PathBuf, max: u64, keep: usize) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file,
            size,
            max,
            keep,
        })
    }

    fn rotate(&mut self) -> io::Result<()> {
        let _ = self.file.flush();
        if self.keep > 0 {
            // 从最老的一份开始往前挪：path.(keep-1) -> path.keep ... path -> path.1
            for i in (1..=self.keep).rev() {
                let from = if i == 1 {
                    self.path.clone()
                } else {
                    suffixed(&self.path, i - 1)
                };
                let to = suffixed(&self.path, i);
                if from.exists() {
                    let _ = std::fs::rename(&from, &to);
                }
            }
        }
        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.size = 0;
        Ok(())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        if self.max > 0 && self.size > 0 && self.size + buf.len() as u64 > self.max {
            self.rotate()?;
        }
        self.file.write_all(buf)?;
        self.size += buf.len() as u64;
        Ok(())
    }
}

/// 可克隆的文件日志写入器（`tracing` 每条日志调用一次 `make_writer`）。
#[derive(Clone)]
pub struct FileLogger {
    inner: Arc<Mutex<Rotating>>,
}

impl Write for FileLogger {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("日志锁已中毒"))?;
        guard.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("日志锁已中毒"))?;
        guard.file.flush()
    }
}

impl<'a> MakeWriter<'a> for FileLogger {
    type Writer = FileLogger;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub fn parse_level(s: &str) -> LevelFilter {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" => LevelFilter::TRACE,
        "debug" => LevelFilter::DEBUG,
        "warn" | "warning" => LevelFilter::WARN,
        "error" => LevelFilter::ERROR,
        "off" | "none" => LevelFilter::OFF,
        _ => LevelFilter::INFO,
    }
}

/// 初始化文件日志（托盘模式）。`path` 必须是已解析好的绝对路径（`Config::log_file_path`）。
///
/// 注意：`log.file` / `log.max_bytes` / `log.keep` 的修改需要重启进程才生效，
/// `log.level` 同样在启动时固定（重启生效）。
pub fn init_file(cfg: &Config) -> Result<PathBuf, String> {
    let path = cfg.log_file_path();
    let rotating = Rotating::open(path.clone(), cfg.log.max_bytes, cfg.log.keep)
        .map_err(|e| format!("打开日志文件 {} 失败: {e}", path.display()))?;
    let logger = FileLogger {
        inner: Arc::new(Mutex::new(rotating)),
    };
    tracing_subscriber::fmt()
        .with_max_level(parse_level(&cfg.log.level))
        .with_ansi(false)
        .with_target(false)
        .with_writer(logger)
        .try_init()
        .map_err(|e| format!("初始化日志失败: {e}"))?;
    Ok(path)
}

/// 初始化控制台日志（headless 模式调试用）。
pub fn init_console(cfg: &LogCfg) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(parse_level(&cfg.level))
        .with_ansi(false)
        .with_target(false)
        .with_writer(io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size() {
        let dir = std::env::temp_dir().join(format!("ds-proxy-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("proxy.log");

        let mut r = Rotating::open(path.clone(), 20, 2).unwrap();
        r.write_all(b"0123456789").unwrap(); // 10 字节
        r.write_all(b"0123456789").unwrap(); // 累计 20，不超
        assert!(!suffixed(&path, 1).exists());
        r.write_all(b"abc").unwrap(); // 超 20 -> 轮转
        assert!(suffixed(&path, 1).exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(std::fs::read(suffixed(&path, 1)).unwrap().len(), 20);

        r.write_all(b"defghijk").unwrap(); // 3+8=11，不超 20
        r.write_all(b"0123456789").unwrap(); // 超 -> 轮转，旧 .1 -> .2
        assert!(suffixed(&path, 2).exists());
        assert_eq!(std::fs::read(suffixed(&path, 1)).unwrap().len(), 11);
        assert_eq!(std::fs::read(&path).unwrap().len(), 10);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
