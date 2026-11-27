# 从源码编译

简体中文 | [English](BUILD.en.md)

本文面向“拿到源码、想自己构建”的人。作者环境：Windows + rustc 1.96.0（stable）。

## 1. 准备环境

| 平台 | 需要 |
|---|---|
| 通用 | Rust stable（`rustup` 安装即可） |
| Windows | Visual Studio Build Tools，勾选「使用 C++ 的桌面开发」（提供 `link.exe`、`cl.exe`）+ Windows SDK（提供图标用的 `rc.exe`） |
| Linux | `sudo apt install build-essential pkg-config libssl-dev` |
| macOS | `xcode-select --install` |

`rusqlite` 开了 `bundled`，会用 `cc` 现编 SQLite，所以**必须有 C 编译器**；`native-tls` 在 Linux 上走 OpenSSL，所以需要 `libssl-dev`。

## 2. 第一次构建：先联网拉依赖

```bash
cargo fetch --locked
```

> README 里写的 `cargo build --release --offline` 只适用于作者机器（依赖已在本地 `~/.cargo/registry` 缓存中）。
> 新环境直接加 `--offline` 会报 `failed to load source for dependency` 或 `no matching package`。
> 第一次请联网执行上面的 `cargo fetch`，之后想离线构建再加 `--offline` 就没问题了。

## 3. 构建两个版本

```bash
# 内置版：单 exe，首次启动把规则书和内置剧本写进 <exe 所在目录>/data
cargo build --release --locked

# 外置版：不嵌入资源，需要随包提供 data/
cargo build --release --locked --no-default-features
```

产物：`target/release/trpg-bot.exe`（Linux/macOS 为 `target/release/trpg-bot`）。

`--locked` 表示严格按仓库里的 `Cargo.lock` 取版本，避免依赖漂移。

## 4. 需要对外分发时：去掉产物里的本机路径

默认构建会把源码绝对路径（`C:\Users\<你>\...`、`/home/<你>/.cargo/...`）作为 panic 位置字符串写进 exe。
**这不影响运行**——它们只是文本，永远不会被当成文件路径去访问；想干净纯粹是隐私/可复现的考虑。

Windows（用仓库自带脚本，会构建、校验、重新打包）：

```powershell
.\build.ps1
```

Linux / macOS（等价的手工命令）：

```bash
export RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=."
cargo build --release --locked
cargo build --release --locked --no-default-features
unset RUSTFLAGS
```

构建后自查（期望输出 0）：

```bash
grep -a -c "$HOME" target/release/trpg-bot.exe
```

## 5. 冒烟验证

```bash
mkdir -p /tmp/trpg-data
./target/release/trpg-bot --data-dir /tmp/trpg-data --port 18788
```

另开终端访问 `http://127.0.0.1:18788/` 应返回面板页面。
内置版首次启动后，`/tmp/trpg-data` 下应出现 `rulebooks/coc7e/rulebook.db` 和 `scenarios.db`。

## 6. 常见报错

| 报错 | 原因 / 处理 |
|---|---|
| `linker 'link.exe' not found` | 没装 MSVC Build Tools，或没在「Developer Command Prompt」环境里 |
| `failed to find tool. Is 'cl.exe' installed?` | 同上（bundled SQLite 需要 C 编译器） |
| `cargo:warning=rc.exe not found; exe icon skipped` | 缺 Windows SDK 的 `rc.exe`，只影响 exe 图标，不阻断构建 |
| `failed to load source for dependency` / `no matching package` | 加了 `--offline` 但本地没有缓存，去掉它先联网 |
| `error: failed to select a version for ...` | `Cargo.lock` 与依赖不匹配，别删 `Cargo.lock`，或 `cargo update` 后重新构建 |


