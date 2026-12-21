# ds-proxy-rs

给 **calibre viewer** 用的本地 AI 反向代理：Windows 常驻托盘程序，单 exe、无黑框、低内存。

calibre viewer 里只能填「AI URL + API Key」，填不了别的。这个代理夹在 calibre 和上游
（默认腾讯 tokenhub）之间，**自动给 `/chat/completions` 请求注入「关闭思考模式」参数**，
同时保持 SSE 流式输出原样透传，从而更快、更省钱。其余请求原样转发。

- 语言/平台：Rust（`x86_64-pc-windows-msvc`），`#![windows_subsystem = "windows"]`
- 默认监听：`127.0.0.1:18080`，默认上游：`https://tokenhub.tencentmaas.com`
- 旧版 Python 代理（`ai_proxy.py`）已移入 `legacy-python/`，保留作回退

---

## 1. 快速开始

```powershell
# 构建（需要 Rust 工具链；exe 图标需要 Windows SDK 的 rc.exe，没有也能编过）
cargo build --release

# 产物
target\release\ds-proxy-rs.exe      # 约 5.7 MB，拷贝到任意目录双击即可
```

首次双击运行后：

1. 托盘区出现图标（“蓝白红“）。
2. 自动生成 `%APPDATA%\ds-proxy-rs\config.json` 
3. 在 exe 文件所在目录下生成 `log\proxy.log`。
4. 开始监听 `127.0.0.1:18080`。

**calibre viewer 设置**：

| 项       | 值                                            |
| ------- | -------------------------------------------- |
| AI URL  | `http://127.0.0.1:18080/v1`                  |
| API Key | 你的上游 API Key（如 tokenhub 的 `sk-...`），会原样随请求转发 |

> 也可以不填真实 Key：在配置里用 `injections[].headers.set.authorization` 把 Key 写进代理，
> calibre 里就填任意占位符（见 §4 示例）。

### 托盘菜单

| 项                                              | 行为                                       |
| ---------------------------------------------- | ---------------------------------------- |
| `ds-proxy-rs  \|  127.0.0.1:18080 -> upstream` | 状态行（禁用态）                                 |
| 打开配置文件                                         | 用系统默认程序打开 `config.json`                  |
| 重载配置                                           | 重新读取并校验 `config.json`，立刻生效；非法配置会弹窗并保留旧配置 |
| 显示日志文件位置                                       | 弹窗显示 `proxy.log` 的完整路径                    |
| 退出                                             | 取消服务 → 等连接收尾（≤3s）→ 进程彻底退出                |

再次双击 exe 会弹出「ds-proxy-rs 已经在运行了」并退出（命名互斥量单实例）。

### 命令行参数（调试用）

```powershell
ds-proxy-rs.exe --headless              # 不开托盘，日志打到 stderr，Ctrl+C 优雅退出（窗口仍不弹出，需从终端启动）
ds-proxy-rs.exe --config D:\path\config.json
```

### 开机自启（可选）

```powershell
$exe = "C:\path\to\ds-proxy-rs.exe"
reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v ds-proxy-rs /t REG_SZ /d "`"$exe`"" /f
# 取消：reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v ds-proxy-rs /f
```

---

## 2. 验证

```powershell
cargo test          # 25 个测试：13 单测 + 12 契约测试（进程内 mock 上游，覆盖 C1–C10）

# 真实上游端到端（需要代理已运行 + APIKeys.key 里有 hy 的 key）
pwsh .\test.ps1     # 观察：reasoning_content hits: 0，流式输出正常
```

`cargo test` 覆盖的行为契约：

| #   | 契约                                                                           | 测试                                                                                   |
| --- | ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| C1  | 转发 URL = upstream + 原始 path **含 query**                                      | `c1_c2_c3_c4_inject_and_forward`                                                     |
| C2  | 仅 `.../chat/completions`（去尾 `/`）且 body 非空时注入                                 | `c2_injection_boundaries`、`injection::tests::*`                                      |
| C3  | JSON object → 覆盖写 `thinking`；非法 JSON / 非 object → 原始字节透传；中文不转义               | `c1_*`、`c2_injection_boundaries`                                                     |
| C4  | hop-by-hop 头 + `host` + `content-length` 被剔除；host / content-length 由客户端按上游重算 | `c1_*`、`forwarded_host_is_upstream_not_proxy`                                        |
| C5  | 上游有 `content-length` → 保留且与字节数一致；无 → chunked；两者不共存                           | `c5_stream_without_content_length_is_chunked`、`c5_response_content_length_preserved` |
| C6  | `HEAD` / `204` / `304` / `1xx` 无响应体                                          | `c6_no_body_scenarios`                                                               |
| C7  | SSE 逐块转发；客户端提前断开不影响后续请求                                                      | `c7_sse_streams_incrementally`、`c7_client_disconnect_does_not_break_proxy`           |
| C8  | 上游 4xx/5xx 原样透传（状态/body/content-type）；连接失败 → `502 {"error":"..."}`           | `c8_upstream_http_errors_pass_through`、`c8_connect_failure_returns_502_json`         |
| C9  | 仅 GET/HEAD/POST，其余 405                                                       | `c9_unsupported_methods_return_405`                                                  |
| C10 | 上游 DNS 默认只解析 IPv4，可关闭                                                        | `dns::tests::resolves_localhost_to_ipv4_first`                                       |

### 待本机手工验收（GUI 相关，无法自动化）

- [ ] 双击 exe：托盘出现图标、无控制台黑框、任务管理器有 `ds-proxy-rs.exe`
- [ ] 菜单 5 项：状态行文本正确；「打开配置文件」能打开文件；「显示日志文件位置」弹窗显示正确路径
- [ ] 「重载配置」：改 `upstream` 或 `injections` 后保存 → 点重载 → 下一请求生效（日志可见新规则名）
- [ ] 「重载配置」改端口：新端口可用、旧端口拒绝连接；改成被占用端口 → 弹窗报错且旧端口继续服务
- [ ] 「重载配置」把 `config.json` 改成非法 JSON → 弹窗报错、旧配置继续工作
- [ ] 「退出」：托盘图标消失、任务管理器无残留进程
- [ ] 再次双击 exe：弹出「已经在运行了」，点确定后退出
- [ ] calibre viewer 按 §1 填 URL/Key，实际翻译一次，确认流畅且无 reasoning

---

## 3. 配置：`%APPDATA%\ds-proxy-rs\config.json`

首次运行自动生成。所有字段都有默认值，缺字段不会报错。**修改后点托盘「重载配置」生效**，
无需重启；只有 `log.*` 三项需要重启进程。

### 3.1 顶层字段

| 字段                                       | 类型       | 默认                                     | 说明                                             |
| ---------------------------------------- | -------- | -------------------------------------- | ---------------------------------------------- |
| `listen.host`                            | string   | `"127.0.0.1"`                          | 仅本机回环（`localhost` 等价 127.0.0.1）                |
| `listen.port`                            | u16      | `18080`                                | 改端口后重载会重建 listener                             |
| `upstream`                               | string   | `"https://tokenhub.tencentmaas.com"`   | 上游根地址，末尾 `/` 自动剥掉                              |
| `network.ipv4_only`                      | bool     | `true`                                 | 只解析 IPv4（解决 IPv6 不通时卡几十秒）                      |
| `network.connect_timeout_secs`           | u64      | `10`                                   | TCP+TLS 连接超时                                   |
| `network.response_head_timeout_secs`     | u64      | `120`                                  | 等待上游响应头的上限（SSE 正文不受此限制）                        |
| `network.stream_idle_timeout_secs`       | u64      | `300`                                  | 响应体相邻两块之间的最大间隔，超时即关闭该流                         |
| `network.max_body_bytes`                 | usize    | `33554432`                             | 请求体上限（32 MiB），超限返回 413                         |
| `proxy.strip_request_headers`            | string[] | hop-by-hop + `host` + `content-length` | 转发前从请求剔除的头（大小写不敏感）                             |
| `proxy.strip_response_headers`           | string[] | hop-by-hop + `content-length`          | 转发前从响应剔除的头                                     |
| `proxy.preserve_upstream_content_length` | bool     | `true`                                 | 保留上游的 `content-length`（有则定长、无则 chunked）        |
| `injections`                             | 规则数组     | 1 条关思考规则                               | 见 §4                                           |
| `log.file`                               | string   | `log\proxy.log`                        | 相对路径基于 **exe 所在目录**（不是进程 CWD）；支持 `%VAR%` 与绝对路径 |
| `log.level`                              | string   | `"info"`                               | `trace`/`debug`/`info`/`warn`/`error`/`off`    |
| `log.max_bytes`                          | u64      | `10485760`（10 MiB）                     | 单文件上限，超过即轮转（`0` = 不轮转）                         |
| `log.keep`                               | usize    | `1`                                    | 保留历史份数（`proxy.log.1` …）；默认磁盘占用硬上限 ≈ 20 MiB     |
| `runtime.worker_threads`                 | usize    | `2`                                    | tokio 工作线程数                                    |

默认的 hop-by-hop 头清单：
`connection`、`keep-alive`、`proxy-authenticate`、`proxy-authorization`、`te`、`trailers`、
`transfer-encoding`、`upgrade`（响应侧另加 `content-length` 但会被上游原值回填，请求侧另加 `host`、`content-length`）。

### 3.2 环境变量（优先级最高，兼容旧 Python 脚本）

| 变量                   | 覆盖字段                                    |
| -------------------- | --------------------------------------- |
| `DS_PROXY_UPSTREAM`  | `upstream`                              |
| `DS_PROXY_PORT`      | `listen.port`                           |
| `DS_PROXY_IPV4_ONLY` | `network.ipv4_only`（`"0"` = 关闭，其余 = 开启） |

### 3.3 默认配置文件

```json
{
  "listen": { "host": "127.0.0.1", "port": 18080 },
  "upstream": "https://tokenhub.tencentmaas.com",
  "network": {
    "ipv4_only": true,
    "connect_timeout_secs": 10,
    "response_head_timeout_secs": 120,
    "stream_idle_timeout_secs": 300,
    "max_body_bytes": 33554432
  },
  "proxy": {
    "strip_request_headers": ["connection", "keep-alive", "proxy-authenticate",
      "proxy-authorization", "te", "trailers", "transfer-encoding", "upgrade",
      "host", "content-length"],
    "strip_response_headers": ["connection", "keep-alive", "proxy-authenticate",
      "proxy-authorization", "te", "trailers", "transfer-encoding", "upgrade",
      "content-length"],
    "preserve_upstream_content_length": true
  },
  "injections": [
    {
      "name": "disable-thinking",
      "enabled": true,
      "match": { "methods": ["POST"], "path_suffix": "/chat/completions", "require_body": true },
      "body": {
        "require_json_object": true,
        "overwrite": true,
        "set": { "thinking": { "type": "disabled" } },
        "remove": []
      }
    }
  ],
  "log": {
    "file": "log\\proxy.log",
    "level": "info",
    "max_bytes": 10485760,
    "keep": 1
  },
  "runtime": { "worker_threads": 2 }
}
```

注意：`config.json` 里的反斜杠需要写成 `\\`（JSON 转义）。

---

## 4. 注入规则（`injections`）

一条规则 = **匹配条件** + **对 body 的操作** + **对请求头的操作**。规则按数组顺序依次套用，
每条命中的规则名会写进请求日志的 `rules=...` 字段（如 `rules=disable-thinking`），方便确认是否生效。

### 4.1 字段说明

| 字段                         | 类型       | 默认      | 说明                                                                                                      |
| -------------------------- | -------- | ------- | ------------------------------------------------------------------------------------------------------- |
| `name`                     | string   | 必填      | 规则名，出现在日志里                                                                                              |
| `enabled`                  | bool     | `true`  | 缺省视为启用；写 `false` 可临时关掉                                                                                  |
| `match.methods`            | string[] | 空 = 全部  | 如 `["POST"]`                                                                                            |
| `match.path_suffix`        | string   | 空 = 全部  | 剥离 query、去掉尾部 `/` 后做 `ends_with` 判断；`/chat/completions` 会命中 `/v1/chat/completions`、`/chat/completions/` |
| `match.path_regex`         | string   | 无       | 与 `path_suffix` 二选一（同时写则都需满足）；Rust regex 语法                                                             |
| `match.require_body`       | bool     | `false` | `true` 时 body 为空不套用该规则                                                                                  |
| `body.require_json_object` | bool     | `true`  | 仅允许 JSON object 被改写；解析失败/非 object → 该规则 body 部分跳过，**原字节透传**                                             |
| `body.overwrite`           | bool     | `true`  | `true` 覆盖同名键（递归深合并）；`false` 只补缺失的键，客户端已有的值不动                                                            |
| `body.set`                 | object   | `{}`    | 要写入的键值（顶层键，值可嵌套；`overwrite=false` 时递归合并）                                                                |
| `body.remove`              | string[] | `[]`    | 点分路径数组，如 `["reasoning_effort", "thinking.budget_tokens"]`                                               |
| `headers.set`              | object   | `{}`    | 对**请求头**设置/覆盖，大小写不敏感                                                                                    |
| `headers.remove`           | string[] | `[]`    | 从请求头删除                                                                                                  |
| `stop`                     | bool     | `false` | 命中后是否终止后续规则                                                                                             |
| `response`                 | —        | —       | **预留**，v1 只解析不执行（配置了会写一条 warn 日志）                                                                       |

执行顺序：请求头操作先于 body 操作互不影响；body 只有 `body` 非空且在解析成功时才会重新序列化
（紧凑格式、UTF-8，中文不转义）。

### 4.2 示例

**A. 关思考（默认自带，DeepSeek/混元风格）** — 已内置，无需再加。

**B. Qwen 风格：同时关 `enable_thinking`、去掉 `reasoning_effort`**

```json
{
  "name": "qwen-no-think",
  "enabled": true,
  "match": { "methods": ["POST"], "path_suffix": "/chat/completions", "require_body": true },
  "body": {
    "set": { "enable_thinking": false },
    "remove": ["reasoning_effort"]
  }
}
```

**C. 强制模型**（不管 calibre 传什么模型名）

```json
{
  "name": "force-model",
  "match": { "path_suffix": "/chat/completions" },
  "body": { "set": { "model": "hy4-flash" } }
}
```

**D. 统一注入 API Key**（calibre 里 API Key 填任意占位符即可，Key 只保存在本机配置里）

```json
{
  "name": "auth",
  "match": { "path_suffix": "/chat/completions" },
  "headers": { "set": { "authorization": "Bearer sk-你的key" } }
}
```

**E. 只在客户端没传时才补 `thinking`**

```json
{
  "name": "soft-disable-thinking",
  "match": { "path_suffix": "/chat/completions" },
  "body": { "overwrite": false, "set": { "thinking": { "type": "disabled" } } }
}
```

**F. 高成本模型降级**（正则匹配多个路径）

```json
{
  "name": "cheap-model-for-translate",
  "match": { "path_regex": "^/v1/(chat/)?completions$", "methods": ["POST"] },
  "body": { "set": { "model": "hy4-flash" }, "remove": ["reasoning_effort"] }
}
```

---

## 5. 架构

```text
主线程                            tokio 运行时（worker_threads 个线程）
┌──────────────────────┐         ┌──────────────────────────────────────────┐
│ Tray::pump()          │  mpsc   │ control_loop                              │
│  GetMessageW 消息循环  │ ──────► │  Reload → 校验、构建新 Runtime、按需换监听   │
│  tray-icon + muda     │         │  OpenConfig / OpenLog / Quit             │
└──────────────────────┘         │        │                                  │
        ▲  WM_QUIT               │        ▼                                  │
        │                        │  axum::serve(proxy::handle)               │
        └────────────────────────┤   ArcSwap<Runtime> 每请求 load_full()      │
                                 └──────────────────────────────────────────┘
```

- **热重载**：`Runtime = { cfg, reqwest::Client, RuleSet }` 整体构建后 `ArcSwap::store`；
  每次请求只 `load_full()` 一次，拿到的是一致快照。改端口时先成功绑定新 listener 再切换、停旧服务，
  失败则完全回滚并弹窗。
- **超时模型**：`connect_timeout` 管建连；`timeout(response_head)` 只包住 `send()` 等响应头；
  正文流用 `stream_idle_timeout` 做逐块空闲超时，没有总时限（避免误杀长 SSE）。
- **不自动解压**：reqwest 未启用 gzip/brotli/deflate/zstd 特性，上游 `content-encoding` 与
  `content-length` 原样透传，不会出现「头说压缩、body 已解压」的不一致。
- **IPv4 优先**：`dns::Ipv4First` 实现 `reqwest::dns::Resolve`，解析后优先过滤出 IPv4，没有 A 记录才回退 v6。
- **panic 隔离**：release 保持 `panic = "unwind"`，路由套 `tower_http::CatchPanicLayer`，单个请求炸掉不拖垮常驻进程。
- **单实例**：命名互斥量 `Local\ds-proxy-rs-single-instance`，`ERROR_ALREADY_EXISTS` → 弹窗退出。
- **退出**：托盘「退出」→ `CancellationToken::cancel()` → `with_graceful_shutdown` → 等 server task ≤3s
  → `PostThreadMessageW(WM_QUIT)` 唤醒主线程 → 关运行时 → 进程退出。

### 目录结构

```text
ds-proxy-rs/  (仓库根目录)
├── Cargo.toml / Cargo.lock / build.rs
├── assets/icon.ico            蓝色圆 + 白色斜杠；exe 资源（app.rc）与托盘图标共用同一份
├── assets/app.rc
├── src/
│   ├── main.rs                入口、参数、单实例、启动编排、control_loop、Windows 弹窗/打开文件
│   ├── lib.rs                 库入口（供 main 与集成测试共用）
│   ├── config.rs              Config 结构、默认值、校验、env 覆盖、%VAR% 展开
│   ├── injection.rs           规则编译/匹配、body 深合并与 remove、header 注入（含单测）
│   ├── proxy.rs               Runtime、axum 服务、请求处理、流式转发
│   ├── dns.rs                 IPv4 优先 resolver
│   ├── logging.rs             按大小轮转的文件 writer + tracing 初始化
│   ├── tray.rs                托盘图标/菜单/消息泵
│   └── icon.rs                内置 ICO 解码（32bpp BI_RGB）
├── tests/contract.rs          C1–C10 契约测试（进程内 mock 上游）
├── legacy-python/             旧 Python 版（ai_proxy.py + 修复后的 Calibre外挂.bat）
├── docs/                      计划文档 + 设计定稿.md
├── APIKeys.key / test.ps1     真实上游端到端测试（沿用原有资产）
└── 测试的例子.txt              提示词样例（数据文件）
```

---

## 6. 与 Python 版（`legacy-python/ai_proxy.py`）的差异

对齐部分见 §2 契约表。**有意偏离**：

1. 支持 chunked 请求体（Python 只按 `Content-Length` 读 body，chunked 会被当成空 body）。
2. 新增 `network.max_body_bytes`（默认 32 MiB），超限返回 `413 {"error":...}`；Python 无上限。
3. JSON 重新序列化使用紧凑分隔符（`{"a":1}` 而非 `{"a": 1}`），语义相同。
4. 非 GET/HEAD/POST 返回 `405`（Python 是 `501`）。
5. 日志写文件并轮转（Python 打到 stdout）。
6. 3xx 重定向不跟随，原样交给客户端（Python `urlopen` 会自动跟随）——作为代理更符合预期。
7. 若客户端未提供 `Accept`，reqwest 会补 `accept: */*`（Python 无此头）；对 API 无影响。
8. IPv4 优先用 DNS 解析后过滤实现（Python 是 monkey-patch `socket.getaddrinfo`），都可配置关闭。

---

## 7. 已知限制

- 仅 Windows（托盘、单实例、弹窗依赖 Win32）；`log.*` 修改需重启才生效（其余配置热重载）。
- `response` 注入字段为预留，未实现。
- 不跟随重定向、不做多上游/负载均衡/缓存/鉴权（明确非目标）。
- 请求体会整体读入内存（注入需要解析 JSON），受 `max_body_bytes` 约束；响应体全程流式。
- 托盘 GUI 交互（点击、弹窗、气泡）无法自动化，见 §2 手工验收清单。

## 8. 回退到 Python 版

```powershell
cd legacy-python
py .\ai_proxy.py
# 或双击 legacy-python\Calibre外挂.bat
```

两者都监听 `127.0.0.1:18080`，不能同时运行。
