# Model Hub

本地统一 LLM 网关：把不同厂商（OpenAI / Anthropic 兼容协议）的模型映射成**一套统一的模型名和地址**，附带本地 API Key、允许时间段限制、同时间段内的优先级排序，以及总体 / 通道×模型的用量统计。

- 技术栈：Rust（`axum` + `tokio` + `rusqlite`）+ Tauri v2 单进程桌面壳（复用系统 WebView）
- 跨平台：Windows / macOS 行为一致；CLI 与桌面端共用同一个 `gateway-core`
- 默认监听 `127.0.0.1:13456`（`3456` 常被 Claude Code Router 占用，故避开）

## 目录结构

```
model-hub/
├── Cargo.toml                 # workspace
├── crates/
│   ├── gateway-core/          # 业务核心：配置、时间窗、Key、存储、协议转换、上游调用、统计
│   └── gateway-cli/           # 纯命令行版网关（serve / key / channel / stats）
├── apps/desktop/
│   ├── src/                   # Tauri 壳 + 内嵌 axum
│   ├── ui/                    # 零依赖静态管理界面
│   ├── icons/                 # 由 cargo tauri icon 生成的多平台图标
│   └── tauri.conf.json        # 窗口 / 打包 / NSIS 配置
└── scripts/
    ├── install-msvc.ps1       # Windows：安装 VS Build Tools（C++ 工作负载）+ 切换 MSVC 工具链
    ├── build-installer.ps1    # 构建并产出安装包（Windows: NSIS；macOS: dmg/app）
    ├── gen_app_icon.py        # 生成 1024 源图标（纯标准库）
    ├── mock_upstream.py       # 端到端测试用的假上游
    └── e2e_test.py            # 端到端验证脚本
```

## 快速开始（CLI 版）

```bash
# 1. 生成本地 API Key（形如 sk-lh-...；哈希用于校验，明文存本地库供界面随时查看/复制）
cargo run -p gateway-cli -- key add default

# 2. 添加通道：把厂商模型映射到统一模型名 my-coder
cargo run -p gateway-cli -- channel add \
  --name deepseek --virtual-model my-coder \
  --protocol openai --base-url https://api.deepseek.com \
  --api-key sk-xxxx --upstream-model deepseek-chat \
  --priority 10 --windows "09:00-23:00"

# 如需 Bearer Token 鉴权（如 ANTHROPIC_AUTH_TOKEN），加 --auth-mode token
# 3. 启动网关（会打印 Admin token）
cargo run -p gateway-cli -- serve

# 4. 查看用量统计
cargo run -p gateway-cli -- stats --days 7
```

客户端（Claude Code / Codex / 任意 SDK）只需指向统一地址：

```bash
# Anthropic 协议客户端
export ANTHROPIC_BASE_URL="http://127.0.0.1:13456"
export ANTHROPIC_AUTH_TOKEN="sk-lh-..."
export ANTHROPIC_MODEL="my-coder"

# OpenAI 协议客户端
export OPENAI_BASE_URL="http://127.0.0.1:13456/v1"
export OPENAI_API_KEY="sk-lh-..."
```

## 桌面端（管理界面）

桌面端启动时在**同一进程内**拉起网关（`127.0.0.1:13456`），窗口内提供：

- 通道管理：协议类型（`openai` / `anthropic`）、鉴权方式（`api_key` / `token`）、Base URL、凭据、上游模型、优先级、允许时间段、启用开关；支持「复用已有厂商配置」与「批量添加模型」（每行 `本地模型名=上游模型名`），便于同一厂商配多个模型、同一本地模型名映射多个厂商；通道列表支持**一键启用/停用**（停用后不再参与路由），并可按状态（启用/停用）、**通道商（上游域名）**、**模型名称（统一名或上游名，模糊匹配）**快速筛选
- 连接测试：发送最小真实请求，返回 HTTP 状态码、耗时、实际模型名与错误原因；可拉取上游模型列表
- 本地 Key 管理：生成 / **改名**（仅改展示名，Key 与明文不变，历史明细同步改名）/ 查看明文 / 重复复制 / 删除；同名 Key 可创建多个；旧版未保存明文的 Key 可点「补录明文」粘贴客户端正在用的 Key
- 用量看板（分「用量概览 / 请求明细」两个子页，支持定时自动刷新 10s/30s/1min/5min）：
  - 概览：总体指标（请求数、成功/失败、输入/输出/缓存 token、**缓存命中率**、平均耗时）与「通道 × 上游模型」统计表（含每通道**当前实时可用状态、优先级、可用时间段**、缓存命中率）；**按日期 × 模型堆叠柱状图**（可切换 Token 用量 / 请求数）。
  - 大数字自动换算为万 / 百万 / 亿，避免过长。
  - 请求明细：分页（每页 10/20/50/100 条），点「详情」查看该次请求的**请求体与响应体**（JSON 自动格式化，SSE 保留原文；单条超 2 万字符截断），以及明细保留策略与手动清理。
- 系统托盘：关闭窗口不退出程序，隐藏到托盘后网关继续后台运行；托盘菜单「显示主界面 / 退出 Model Hub」，左键单击托盘图标恢复窗口

管理接口在 `/api/*`，需要启动时输出的 Admin token；`/v1/*` 业务接口需要本地 API Key。

## 核心规则

| 规则 | 说明 |
|---|---|
| 模型映射 | 客户端只认 `virtual_model`；一条虚拟模型可挂多个通道（不同厂商/模型） |
| 时间窗 | 每个通道可配多个时间段，支持 `09:00-12:00;14:00-23:00`、跨午夜 `22:00-02:00`、按星期限定；按**本机时区**判断 |
| 排序与回退 | 过滤出当前时间命中的启用通道后，按 `priority` 升序依次尝试：某通道网络错误、上游返回非 2xx 或非法响应时自动回退到下一个候选，全部失败返回 502 并带最后一条错误；没有任何候选返回带原因的 429 |
| 模型名回写 | 返回给客户端的响应里 `model` 统一改写为客户端请求的虚拟模型名（JSON 响应与 SSE 事件均处理），不暴露上游真实模型名 |
| 关闭思考（提速） | 通道可勾选「关闭思考模式」：对 Anthropic 协议上游强制附带 `thinking: {"type":"disabled"}`（如智谱 glm-5.3-flash 默认会先思考数秒~数十秒），首字延迟从数秒降到约 1 秒；CLI 对应 `channel add --disable-thinking` |
| 思考过程透出 | 上游（如智谱 glm-5.3-flash 等 thinking 模型）在 Anthropic 协议下先输出 thinking 块；转成 OpenAI 流式时映射为 `delta.reasoning_content` 实时下发，避免长时间无字节输出被客户端判超时，顺带保留思考过程 |
| thinking 处理 | 转发到非官方 Anthropic 兼容厂商（域名不是 `anthropic.com`）时自动剥离历史消息中的 `thinking` / `redacted_thinking` 块，避免换厂商后签名校验 400；官方 Anthropic 原样保留 |
| 协议 | 入口同时支持 Anthropic `/v1/messages` 与 OpenAI `/v1/chat/completions`；上游为同类协议近透传，跨协议做请求/响应/SSE 转换 |
| 上游鉴权 | `api_key`：OpenAI 发 `Authorization: Bearer`、Anthropic 发 `x-api-key`；`token`：两者统一发 `Authorization: Bearer`（对应 `ANTHROPIC_AUTH_TOKEN` 等）。自定义 Header 可覆盖内置头。网关对客户端同时接受 `x-api-key` 与 `Authorization: Bearer` |
| 连接测试 | `kind=test` 单独记账，不计入业务用量统计 |
| 记账 | 每次调用记录 token、耗时、状态、错误，并保存请求体/响应体（截断至 2 万字符）供明细查看；SSE 流式从末帧提取 usage，缺失时标记为估算 |
| 明细保留 | 默认保留 90 天（可在界面改为 1~3650 天），网关启动时及之后每小时自动清理过期请求明细（含请求/响应体），也可点「立即清理过期明细」手动触发 |
| 缓存命中率 | `cache_read / 总输入`：Anthropic 协议分母为 `input_tokens + cache_read + cache_write`，OpenAI 协议分母为 `prompt_tokens`（已含 cached） |
| 用量统计页 | 默认展示近 7 天、开启定时刷新（10 秒）；定时刷新开关与间隔的修改会自动记在本机，下次启动沿用 |

## 构建与打包

### Windows

```powershell
# 1. 安装 MSVC 工具链（需要管理员权限，会弹 UAC；下载约 2-4 GB）
powershell -ExecutionPolicy Bypass -File scripts\install-msvc.ps1

# 2. 构建并产出 NSIS 安装包
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

产物：`target\x86_64-pc-windows-msvc\release\bundle\nsis\Model Hub_0.4.5_x64-setup.exe`（按当前用户安装，无需管理员；WebView2 缺失时安装器会引导安装）。

> 说明：Tauri 官方 Windows 目标要求 MSVC 工具链。用 MinGW（`windows-gnu`）虽能链接出 exe，但资源合并失败会导致 WebView2 初始化卡死，请不要用 GNU 工具链打桌面包；`gateway-cli` 不受此限制。

### macOS

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin   # 按需
# 通用二进制（Apple Silicon + Intel）
pwsh scripts/build-installer.ps1 -Bundles dmg,app
```

签名与公证需自行配置 `APPLE_CERTIFICATE` / `APPLE_ID` 等环境变量（Tauri 官方流程）。

### cargo-tauri 来源

`build-installer.ps1` 优先用 PATH 里的 `cargo-tauri`，否则用仓库旁的 `.toolchain\tauri-cli\cargo-tauri.exe`（预编译 2.7.1）。也可以自己装：

```bash
cargo install tauri-cli --version "^2"
```

## 测试

```bash
cargo test -p gateway-core -p gateway-cli     # 单元测试
python scripts/mock_upstream.py               # 终端 A：假上游（OpenAI + Anthropic 各一个）
cargo run -p gateway-cli --bin model-hub-test -- serve --bind 127.0.0.1:13457   # 终端 B：测试网关
python scripts/e2e_test.py                    # 终端 C：端到端验证（脚本自动启动 model-hub-test，端口 13457）
```

> 测试进程与正式进程**刻意不同名、不同端口**：正式为 `Model Hub.exe`（桌面端内嵌网关）/ `model-hub.exe`（CLI，默认 13456），测试为 `model-hub-test.exe`（13457）。清理测试进程只应针对 `model-hub-test.exe`，不要用 `taskkill /IM model-hub.exe` 之类的按名批量查杀，避免误伤正在使用的正式实例。

## 已知限制

- 不做智能路由 / 自动故障转移：同一时间窗内命中多条通道时固定取 `priority` 最小者，上游失败直接返回错误并记账。
- 协议转换覆盖 `system` / `tools` / `tool_use` / `tool_result` / SSE 流式与 usage 提取；`thinking`、prompt caching 等厂商私有字段跨协议时会丢失。
- 上游 API Key 目前保存在本地 SQLite（`%LOCALAPPDATA%\model-hub\gateway.db`），尚未接入系统钥匙串加密。
