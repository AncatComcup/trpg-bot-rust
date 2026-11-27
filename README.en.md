# trpg-bot

[简体中文](README.md) | English

A single-process TRPG engine: Rust core + browser panel + SQLite saves.

Supports AI scenario segmentation, scene linking, pre-generated investigators, multiple campaign saves, and Telegram / QQ gateways.

## Features

- Scenario import: Markdown in, two-stage AI segmentation (split scenes first, then link them)
- Segmentation editing: undo, retitle/retype, split, merge
- Scenes and reference material: scene / pregen / npc / item / handout / appendix
- Non-linear flow: scene jumps, return-type nodes, reference linking
- Keeper panel: scenarios, campaigns, chat, model and gateway settings
- Bundled content: CoC 7e rulebook + 4 built-in scenarios
- Single-file deployment: the embedded build ships the rulebook and scenario library inside the exe
- Windows tray: launching with no arguments starts the tray host

## Building

Prerequisites, platform differences and troubleshooting: [BUILD.en.md](BUILD.en.md).

### Prerequisites

- Rust stable
- A C compiler (`rusqlite` uses bundled SQLite)
- For the Windows target, `rc.exe` from the Windows SDK (used for the exe icon; if it is missing you only get a warning, the build still succeeds)

### Embedded build (single exe)

The rulebook and built-in scenario library are compiled into the exe and written to `data` on first start.

```powershell
cargo build --release
```

Output:

```text
target\release\trpg-bot.exe
```

### Portable build (exe + pre-initialised data)

Neither the rulebook nor the scenario library is embedded, and nothing is seeded at startup — the bundled `data` directory is used as-is.

```powershell
cargo build --release --no-default-features
```

Output:

```text
target\release\trpg-bot.exe
```

The portable build requires shipping:

```text
data\
├─ saves.db
├─ scenarios.db
└─ rulebooks\coc7e\rulebook.db
```

If these are missing, the log says:

```text
[init] 外置模式不播种：请随包提供 data/scenarios.db 与 data/rulebooks/
```

### Release build (without local paths)

A plain `cargo build --release` embeds absolute source paths from the build machine (`C:\Users\<user>\...`, `$HOME/.cargo/...`) into the exe as panic-location strings. For releases, build with the script:

```powershell
.\build.ps1
```

It sets `--remap-path-prefix` (user directory → `~`, repository directory → `.`), builds both the embedded and portable variants, verifies that no local paths are left in the artifacts, and repackages everything under `dist\`.

## Running

Start in tray mode on Windows (no arguments):

```powershell
.\trpg-bot.exe
```

Start the HTTP server directly:

```powershell
.\trpg-bot.exe --port 8788
```

Use a custom data directory:

```powershell
.\trpg-bot.exe --data-dir C:\game\trpg-bot\data --port 8788
```

Default data directory:

```text
<directory containing the exe>\data
```

Default port: `8788`

Panel URL:

```text
http://127.0.0.1:8788
```

### Windows tray arguments

```text
--tray           tray mode
--autostart-on   enable launch at login
--autostart-off  disable launch at login
```

## Data directory

```text
data\
├─ saves.db                         settings, campaigns, chat, sessions
├─ scenarios.db                     scenario library
├─ rulebooks\coc7e\rulebook.db      rulebook
├─ sessions\                        session logs
└─ server.log                       server log
```

The embedded build creates these files on first start; the portable build uses the bundled `data` as-is.

## Configuration

Fill in the panel's "Settings":

- LLM Base URL
- API key environment variable name
- Model name

These can also be overridden with environment variables:

```text
TRPG_LLM_BASE_URL
TRPG_LLM_API_KEY
TRPG_LLM_MODEL
TRPG_LLM_TIMEOUT_MS
```

Gateway settings are entered manually on the "Channels" page:

- Telegram: token, allow, requireMention
- QQ: appId, appSecret, allow

## Bundled content

The repository **does not** ship the rulebook or scenario text (copyrighted — see License). `resources/` holds empty schemas only:

- `resources\rulebooks\coc7e\rulebook.db`: empty rulebook DB (schema only)
- `resources\scenarios\scenarios.db`: empty scenario DB (schema only)

On first start these empty schemas are copied into `data`. To actually play you need your own content:

- **Scenarios**: paste Markdown in the panel's import dialog; the AI segmentation agent stores it
- **Rulebook**: build your own `rulebook.db` and place it in `data\rulebooks\coc7e\` (use the empty DB above as the schema reference)

The other files under `resources\` are original to this project and are embedded into the exe at compile time:

```text
resources\
├─ web\index.html
├─ persona.md
├─ extract_persona.md
├─ trpg.ico
└─ trpg-icon-preview.png
```

## Platform support

### Windows

- Tray and launch at login
- exe file icon and tray icon
- The Windows SDK `rc.exe` is needed to build the icon resource

### Linux

Dependencies:

```bash
sudo apt install build-essential pkg-config libssl-dev
```

Build:

```bash
cargo build --release
```

No tray and no launch at login; launching with no arguments runs the HTTP server directly.

### macOS

Dependencies:

```bash
xcode-select --install
```

Build:

```bash
cargo build --release
```

No tray; once running, open `http://127.0.0.1:8788`.

## Distribution

### Embedded build

Ship just:

```text
trpg-bot.exe
```

### Portable build

Ship the whole directory:

```text
trpg-bot\
├─ trpg-bot.exe
└─ data\
```

Compress it and it is ready to distribute.

## Project layout

```text
src\
├─ main.rs            HTTP server, routes, startup and settings
├─ extract.rs         scenario segmentation agent, tools and prompts
├─ scenario_io.rs     scenario / reference / link data layer
├─ tools.rs           TRPG tools and state
├─ prompt.rs          personas, prompts, save schema
├─ telegram.rs        Telegram gateway
├─ qq.rs              QQ gateway
├─ tray.rs            Windows tray
├─ session_log.rs     session logs and process lock
└─ ...

resources\
├─ rulebooks\          empty rulebook schema
├─ scenarios\          empty scenario schema
├─ web\                web assets (console)
├─ persona.md          chat persona (trpg-bot)
├─ extract_persona.md  scenario extraction persona
└─ trpg.ico            Windows exe icon resource

build.rs               build script
Cargo.toml
Cargo.lock
```

## Development

Checks:

```powershell
cargo check --release
cargo check --release --no-default-features
```

Zero warnings expected.

Release builds:

```powershell
cargo build --release
cargo build --release --no-default-features
```

## License

The code is released under the MIT license; see [LICENSE](LICENSE).

The bundled CoC 7e rulebook and scenarios (`resources/rulebooks`, `resources/scenarios`) remain the property of their respective publishers and are **not covered by the MIT license** — verify your rights before redistributing them.

This project is developed entirely by AI, with no human slop.
