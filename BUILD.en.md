# Building from source

[简体中文](BUILD.md) | English

For people who have the source and want to build it themselves. Author's environment: Windows + rustc 1.96.0 (stable).

## 1. Prerequisites

| Platform | Required |
|---|---|
| All | Rust stable (installed via `rustup` is fine) |
| Windows | Visual Studio Build Tools with the "Desktop development with C++" workload (`link.exe`, `cl.exe`) + the Windows SDK (`rc.exe` for the exe icon) |
| Linux | `sudo apt install build-essential pkg-config libssl-dev` |
| macOS | `xcode-select --install` |

`rusqlite` enables `bundled`, so SQLite is compiled from source with `cc` — **a C compiler is mandatory**. `native-tls` uses OpenSSL on Linux, hence `libssl-dev`.

## 2. First build: fetch dependencies online

```bash
cargo fetch --locked
```

> The `cargo build --release --offline` shown in the README only works on the author's machine, where the dependencies are already cached in `~/.cargo/registry`.
> On a fresh environment `--offline` fails with `failed to load source for dependency` or `no matching package`.
> Run the `cargo fetch` above once, then `--offline` works afterwards.

## 3. Build the two variants

```bash
# Embedded: single exe; on first start it writes the rulebook and
# built-in scenarios into <directory containing the exe>/data
cargo build --release --locked

# Portable: no embedded resources, requires shipping data/
cargo build --release --locked --no-default-features
```

Output: `target/release/trpg-bot.exe` (`target/release/trpg-bot` on Linux/macOS).

`--locked` pins dependency versions to the committed `Cargo.lock`.

## 4. For distribution: strip local paths from the artifacts

A default build embeds absolute source paths (`C:\Users\<you>\...`, `/home/<you>/.cargo/...`) into the exe as panic-location strings.
**This does not affect execution** — they are plain text and are never opened as file paths; removing them is about privacy and reproducible builds.

Windows (uses the repository script — builds, verifies, repackages):

```powershell
.\build.ps1
```

Linux / macOS (the equivalent manual commands):

```bash
export RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=."
cargo build --release --locked
cargo build --release --locked --no-default-features
unset RUSTFLAGS
```

Verify afterwards (expect `0`):

```bash
grep -a -c "$HOME" target/release/trpg-bot.exe
```

## 5. Smoke test

```bash
mkdir -p /tmp/trpg-data
./target/release/trpg-bot --data-dir /tmp/trpg-data --port 18788
```

Open `http://127.0.0.1:18788/` in another terminal; the panel should respond.
After the first start of the embedded build, `/tmp/trpg-data` should contain `rulebooks/coc7e/rulebook.db` and `scenarios.db`.

## 6. Common errors

| Error | Cause / fix |
|---|---|
| `linker 'link.exe' not found` | MSVC Build Tools missing, or not running inside a "Developer Command Prompt" |
| `failed to find tool. Is 'cl.exe' installed?` | Same as above (bundled SQLite needs a C compiler) |
| `cargo:warning=rc.exe not found; exe icon skipped` | Windows SDK's `rc.exe` missing; only the exe icon is affected, the build still succeeds. Set `RC` to point at your own `rc.exe` to restore it |
| `failed to load source for dependency` / `no matching package` | `--offline` was used without a warm cache; drop it and build online once |
| `error: failed to select a version for ...` | `Cargo.lock` out of sync with dependencies; don't delete `Cargo.lock`, or run `cargo update` and rebuild |

