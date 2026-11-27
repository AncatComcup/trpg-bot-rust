# trpg-bot

简体中文 | [English](README.en.md)

单进程 TRPG 跑团引擎：Rust 核心 + 浏览器面板 + SQLite 存档。

支持 AI 剧本分幕、场景连边、预设调查员、多战役存档，以及 Telegram / QQ 通道。

## 功能

- 剧本导入：Markdown 导入，AI 两阶段分幕（先切节，再连边）
- 分幕修正：撤销、改标题/类型、拆分、合并
- 场景与参考材料：scene / pregen / npc / item / handout / appendix
- 非线性剧情：场景跳转、返回型节点、参考材料关联
- 跑团面板：剧本、战役、对话、模型与通道配置
- 内置内容：CoC 7e 规则书 + 4 个内置剧本
- 单文件部署：内置版 exe 自带规则书和剧本库
- Windows 托盘：无参数启动即为托盘宿主

## 构建

依赖、平台差异与常见报错的完整说明见 [BUILD.md](BUILD.md)。

### 环境

- Rust stable
- C 编译器（`rusqlite` 使用 bundled SQLite）
- Windows 目标额外需要 Windows SDK 的 `rc.exe`（用于 exe 图标；找不到只警告，不阻断构建）

### 内置版（单 exe）

规则书与内置剧本库编译进 exe，首次启动写入 `data`。

```powershell
cargo build --release
```

产物：

```text
target\release\trpg-bot.exe
```

### 外置版（exe + 已初始化 data）

不嵌入规则书和剧本库，启动时也不播种，直接使用随包的 `data`。

```powershell
cargo build --release --no-default-features
```

产物：

```text
target\release\trpg-bot.exe
```

外置版需要随包提供：

```text
data\
├─ saves.db
├─ scenarios.db
└─ rulebooks\coc7e\rulebook.db
```

如果缺少这些文件，日志会提示：

```text
[init] 外置模式不播种：请随包提供 data/scenarios.db 与 data/rulebooks/
```

### 发布构建（不带本机路径）

默认 `cargo build --release` 会把本机源码绝对路径（`C:\Users\<用户名>\...`、`$HOME/.cargo/...`）作为 panic 位置字符串写进 exe。发布前用脚本构建：

```powershell
.\build.ps1
```

脚本会设置 `--remap-path-prefix`（用户目录 → `~`，仓库目录 → `.`），构建内置版与外置版、校验产物中不含本机路径，并在 `dist\` 重新打包。

## 运行

Windows 无参数启动（托盘）：

```powershell
.\trpg-bot.exe
```

直接启动 HTTP 服务：

```powershell
.\trpg-bot.exe --port 8788
```

指定数据目录：

```powershell
.\trpg-bot.exe --data-dir C:\game\trpg-bot\data --port 8788
```

默认数据目录：

```text
<exe 所在目录>\data
```

默认端口：`8788`

面板地址：

```text
http://127.0.0.1:8788
```

### Windows 托盘参数

```text
--tray           托盘模式
--autostart-on   开机自启动
--autostart-off  取消开机自启动
```

## 数据目录

```text
data\
├─ saves.db                         配置、战役、聊天、会话
├─ scenarios.db                     剧本库
├─ rulebooks\coc7e\rulebook.db      规则书
├─ sessions\                        会话日志
└─ server.log                       服务日志
```

内置版首次启动会自动生成这些文件；外置版直接使用随包 data。

## 配置

在面板「设置」中填写：

- LLM Base URL
- API Key 环境变量名
- 模型名

也可以用环境变量覆盖：

```text
TRPG_LLM_BASE_URL
TRPG_LLM_API_KEY
TRPG_LLM_MODEL
TRPG_LLM_TIMEOUT_MS
```

通道配置在「通道」页手动填写：

- Telegram：token、allow、requireMention
- QQ：appId、appSecret、allow

## 内置内容

仓库**不包含**规则书与剧本正文（版权内容，见「许可」）。`resources/` 下只有空白表结构：

- `resources\rulebooks\coc7e\rulebook.db`：规则书空库（仅表结构）
- `resources\scenarios\scenarios.db`：剧本空库（仅表结构）

首次启动会把这两份空结构写进 `data`。要真正跑团，得自己准备内容：

- **剧本**：在面板「导入」里粘贴 Markdown，AI 分幕后入库
- **规则书**：自行构建 `rulebook.db` 放进 `data\rulebooks\coc7e\`（表结构参考上面那份空库）

`resources\` 下的其它文件是项目自有资源，编译期嵌入 exe：

```text
resources\
├─ web\index.html
├─ persona.md
├─ extract_persona.md
├─ trpg.ico
└─ trpg-icon-preview.png
```

## 平台支持

### Windows

- 托盘与开机自启动
- exe 文件图标和托盘图标
- 需要 Windows SDK `rc.exe` 构建图标资源

### Linux

依赖：

```bash
sudo apt install build-essential pkg-config libssl-dev
```

构建：

```bash
cargo build --release
```

没有托盘和开机自启动；无参数启动会直接运行 HTTP 服务。

### macOS

依赖：

```bash
xcode-select --install
```

构建：

```bash
cargo build --release
```

没有托盘；运行后打开 `http://127.0.0.1:8788`。

## 分发

### 内置版

只分发：

```text
trpg-bot.exe
```

### 外置版

分发整个目录：

```text
trpg-bot\
├─ trpg-bot.exe
└─ data\
```

压缩后即可分发。

## 项目结构

```text
src\
├─ main.rs            HTTP 服务、路由、启动与配置
├─ extract.rs         剧本分幕 agent、工具与提示词
├─ scenario_io.rs     剧本/参考/连边数据层
├─ tools.rs           跑团工具与状态
├─ prompt.rs          人设、提示词、存档 schema
├─ telegram.rs        Telegram 通道
├─ qq.rs              QQ 通道
├─ tray.rs            Windows 托盘
├─ session_log.rs     会话日志与进程锁
└─ ...

resources\
├─ rulebooks\          规则书空结构
├─ scenarios\          剧本空结构
├─ web\                web资源(控制台)
├─ persona.md          聊天人设(trpg-bot)
├─ extract_persona.md  剧本提取人设
└─ trpg.ico            Windows exe 图标资源

build.rs               构建脚本
Cargo.toml
Cargo.lock
```

## 开发

检查：

```powershell
cargo check --release
cargo check --release --no-default-features
```

要求 0 警告。

发布构建：

```powershell
cargo build --release
cargo build --release --no-default-features
```

## 许可

代码以 MIT 许可发布，见 [LICENSE](LICENSE)。

内置的 CoC 7e 规则书与剧本（`resources/rulebooks`、`resources/scenarios`）版权归原出版方所有，**不在 MIT 许可范围内**，公开分发前请自行确认授权。

本项目完全由AI开发，不含人类泔水