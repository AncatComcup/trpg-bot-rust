use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// 目标架构在 Windows SDK 里的目录名
fn arch_dir(arch: &str) -> &'static str {
    match arch {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    }
}

/// 把 `10.0.22621.0` 之类的目录名转成可比较的数字序列（字符串排序会把 9999 排在 10000 之后）
fn version_key(name: &str) -> Vec<u64> {
    name.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// 读 HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots 的 KitsRoot10（winres 用的也是这个键）
#[cfg(windows)]
fn registry_kits_root() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: usize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut core::ffi::c_void,
            size: *mut u32,
        ) -> i32;
    }
    const HKEY_LOCAL_MACHINE: usize = 0x8000_0002;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let subkey = wide(r"SOFTWARE\Microsoft\Windows Kits\Installed Roots");
    let value = wide("KitsRoot10");
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr() as *mut core::ffi::c_void,
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let length = (size as usize / 2).saturating_sub(1);
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])))
}

#[cfg(not(windows))]
fn registry_kits_root() -> Option<PathBuf> {
    None
}

/// SDK 的 `bin` 候选目录，按可信度排序
fn sdk_bin_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(dir) = env::var("WindowsSdkDir") {
        if !dir.trim().is_empty() {
            roots.push(PathBuf::from(dir).join("bin"));
        }
    }
    if let Some(kits) = registry_kits_root() {
        roots.push(kits.join("bin"));
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"));
    roots.push(PathBuf::from(r"C:\Program Files\Windows Kits\10\bin"));
    roots
}

/// 在各候选根目录下按版本号从新到旧找 `<version>\<arch>\rc.exe`
fn find_in_sdk(arch: &str) -> Option<PathBuf> {
    let dir = arch_dir(arch);
    for root in sdk_bin_roots() {
        let Ok(entries) = fs::read_dir(&root) else { continue };
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        versions.sort_by_key(|path| {
            version_key(&path.file_name().unwrap_or_default().to_string_lossy())
        });
        for version in versions.iter().rev() {
            let candidate = version.join(dir).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths).map(|dir| dir.join(name)).find(|path| path.is_file())
}

/// 按 RC → WindowsSdkDir → 注册表 → 常见安装路径 → PATH 的顺序找资源编译器
fn find_rc(arch: &str) -> Option<PathBuf> {
    if let Ok(path) = env::var("RC") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        println!("cargo:warning=RC points to a missing file, ignoring: {}", path.display());
    }
    if let Some(found) = find_in_sdk(arch) {
        return Some(found);
    }
    find_in_path("rc.exe").or_else(|| find_in_path("llvm-rc.exe"))
}

fn main() {
    println!("cargo:rerun-if-changed=resources/trpg.ico");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    if env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon = manifest.join("resources").join("trpg.ico");
    if !icon.is_file() {
        println!("cargo:warning=tray icon missing: {}", icon.display());
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_file = out.join("trpg.rc");
    let res_file = out.join("trpg.res");
    let escaped = icon.display().to_string().replace('\\', "\\\\");
    if fs::write(&rc_file, format!("1 ICON \"{}\"\n", escaped)).is_err() {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let Some(rc) = find_rc(&arch) else {
        println!("cargo:warning=rc.exe not found; exe icon skipped");
        return;
    };
    let status = Command::new(rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    match status {
        Ok(status) if status.success() && res_file.is_file() => {
            println!("cargo:rustc-link-arg={}", res_file.display());
        }
        _ => println!("cargo:warning=rc.exe failed; exe icon skipped"),
    }
}
