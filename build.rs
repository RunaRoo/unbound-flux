use serde::Deserialize;
use std::{
    env,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Deserialize)]
struct WindowsInfo {
    file_description: String,
    product_name: String,
    company_name: String,
    legal_copyright: String,
    original_filename: String,
    internal_name: String,
}

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=assets/branding/FluxIcon.ico");
    println!("cargo:rerun-if-changed=assets/windows/info.json");

    if let Err(error) = run() {
        panic!("Flux build script failed: {error}");
    }
}

/// The Cargo version, the commit behind a `+`, and `.modified` when the code
/// differs from it; and the commit's day. Just the version outside of git.
fn commit_version(manifest: &Path) -> (String, String) {
    let number = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let git = |arguments: &[&str]| {
        let output = Command::new("git").current_dir(manifest).args(arguments).output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    // Not some other repository that this folder was unpacked into.
    if git(&["ls-files", "--error-unmatch", "Cargo.toml"]).is_none() { return (number, String::new()); }
    // Every commit and checkout adds a line here.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={}", manifest.join(log).display());
    }
    let head = git(&["log", "-1", "--format=%h %cs"]).unwrap_or_default();
    let Some((commit, date)) = head.split_once(' ') else { return (number, String::new()); };
    let changes = git(&["status", "--porcelain", "--untracked-files=no", "--", "src", "vendor", "Cargo.toml", "Cargo.lock", "build.rs"]).unwrap_or_default();
    let modified = if changes.is_empty() { "" } else { ".modified" };
    (format!("{number}+{commit}{modified}"), date.to_owned())
}

fn run() -> Result<(), String> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is missing")?);
    let source_fingerprint = source_fingerprint(&manifest)?;
    println!("cargo:rustc-env=FLUX_SOURCE_FINGERPRINT={source_fingerprint:016x}");
    let (version, date) = commit_version(&manifest);
    println!("cargo:rustc-env=FLUX_VERSION={version}");
    println!("cargo:rustc-env=FLUX_COMMIT_DATE={date}");

    package_platform_shell()
}

fn package_platform_shell() -> Result<(), String> {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is missing")?);

    match target_os.as_str() {
        "windows" => {
            let resource = build_windows_resource(&manifest)?;
            if let Some(resource) = resource {
                println!("cargo:rustc-link-arg-bin=unbound-flux={}", resource.display());
            }
        }
        _ => {}
    }
    Ok(())
}

fn build_windows_resource(manifest: &Path) -> Result<Option<PathBuf>, String> {
    let info_path = manifest.join("assets/windows/info.json");
    let info_source = fs::read_to_string(&info_path)
        .map_err(|error| format!("read {}: {error}", info_path.display()))?;
    let info: WindowsInfo = serde_json::from_str(&info_source)
        .map_err(|error| format!("parse {}: {error}", info_path.display()))?;
    let icon = manifest.join("assets/branding/FluxIcon.ico");
    if !icon.is_file() {
        return Err(format!("Windows icon is missing: {}", icon.display()));
    }

    let package_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let numeric = windows_numeric_version(&package_version);
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?);
    let rc = out.join("unbound-flux.rc");
    let res = out.join("unbound-flux.res");
    let resource_source = format!(
        "1 ICON \"{}\"\n\
1 VERSIONINFO\n\
 FILEVERSION {},{},{},{}\n\
 PRODUCTVERSION {},{},{},{}\n\
 FILEFLAGSMASK 0x3fL\n\
 FILEFLAGS 0x0L\n\
 FILEOS 0x40004L\n\
 FILETYPE 0x1L\n\
 FILESUBTYPE 0x0L\n\
BEGIN\n\
  BLOCK \"StringFileInfo\"\n\
  BEGIN\n\
    BLOCK \"040904B0\"\n\
    BEGIN\n\
      VALUE \"CompanyName\", \"{}\\0\"\n\
      VALUE \"FileDescription\", \"{}\\0\"\n\
      VALUE \"FileVersion\", \"{}\\0\"\n\
      VALUE \"InternalName\", \"{}\\0\"\n\
      VALUE \"LegalCopyright\", \"{}\\0\"\n\
      VALUE \"OriginalFilename\", \"{}\\0\"\n\
      VALUE \"ProductName\", \"{}\\0\"\n\
      VALUE \"ProductVersion\", \"{}\\0\"\n\
    END\n\
  END\n\
  BLOCK \"VarFileInfo\"\n\
  BEGIN\n\
    VALUE \"Translation\", 0x0409, 1200\n\
  END\n\
END\n",
        icon.to_string_lossy().replace('\\', "/"),
        numeric[0], numeric[1], numeric[2], numeric[3],
        numeric[0], numeric[1], numeric[2], numeric[3],
        rc_string(&info.company_name),
        rc_string(&info.file_description),
        rc_string(&commit_version(manifest).0),
        rc_string(&info.internal_name),
        rc_string(&info.legal_copyright),
        rc_string(&info.original_filename),
        rc_string(&info.product_name),
        rc_string(&commit_version(manifest).0),
    );
    fs::write(&rc, resource_source)
        .map_err(|error| format!("write Windows resource {}: {error}", rc.display()))?;

    if try_windres(&rc, &res)? || try_rc_exe(&rc, &res)? {
        return Ok(Some(res));
    }

    println!(
        "cargo:warning=No Windows resource compiler was found; executable will build without icon/version metadata. Install windres/llvm-windres or use an MSVC Developer Command Prompt with rc.exe available"
    );
    Ok(None)
}

fn try_windres(rc: &Path, res: &Path) -> Result<bool, String> {
    let mut candidates = Vec::new();
    if let Ok(tool) = env::var("WINDRES") {
        if !tool.trim().is_empty() {
            candidates.push(tool);
        }
    }
    candidates.extend(["windres".to_owned(), "llvm-windres".to_owned()]);
    for tool in candidates {
        match Command::new(&tool)
            .arg(rc)
            .arg("-O")
            .arg("coff")
            .arg("-o")
            .arg(res)
            .status()
        {
            Ok(status) if status.success() => return Ok(true),
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("run Windows resource compiler '{tool}': {error}")),
        }
    }
    Ok(false)
}

fn try_rc_exe(rc: &Path, res: &Path) -> Result<bool, String> {
    let mut candidates = Vec::new();
    if let Ok(tool) = env::var("RC") {
        if !tool.trim().is_empty() {
            candidates.push(tool);
        }
    }
    candidates.extend(["rc.exe".to_owned(), "llvm-rc".to_owned()]);
    // Outside of a Developer Command Prompt: the newest installed Windows SDK.
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        let mut kits = fs::read_dir(Path::new(&root).join("Windows Kits/10/bin")).into_iter().flatten().flatten()
            .map(|kit| kit.path().join("x64/rc.exe")).filter(|tool| tool.is_file()).collect::<Vec<_>>();
        kits.sort();
        candidates.extend(kits.pop().map(|tool| tool.to_string_lossy().into_owned()));
    }
    for tool in candidates {
        let output = format!("/fo{}", res.display());
        match Command::new(&tool)
            .arg("/nologo")
            .arg(output)
            .arg(rc)
            .status()
        {
            Ok(status) if status.success() => return Ok(true),
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("run Windows resource compiler '{tool}': {error}")),
        }
    }
    Ok(false)
}

fn windows_numeric_version(version: &str) -> [u16; 4] {
    let mut output = [0_u16; 4];
    for (index, component) in version.split('.').take(4).enumerate() {
        let digits = component.chars().take_while(|character| character.is_ascii_digit()).collect::<String>();
        output[index] = digits.parse::<u16>().unwrap_or(0);
    }
    output
}

fn rc_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\r', " ").replace('\n', " ")
}

fn source_fingerprint(manifest: &Path) -> Result<u64, String> {
    let mut files = collect_files(&manifest.join("src"))?
        .into_iter()
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("rs"))
        .collect::<Vec<_>>();
    files.push(manifest.join("Cargo.toml"));
    files.push(manifest.join("build.rs"));
    files.sort();
    let mut hash = 0xcbf29ce484222325u64;
    for path in files {
        let relative = path.strip_prefix(manifest).unwrap_or(&path).to_string_lossy();
        hash = fnv1a_continue(hash, relative.as_bytes());
        let bytes = fs::read(&path).map_err(|error| format!("read {} for source fingerprint: {error}", path.display()))?;
        hash = fnv1a_continue(hash, &bytes);
    }
    Ok(hash)
}

fn collect_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    fn walk(root: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(root).map_err(|error| format!("read {}: {error}", root.display()))? {
            let entry = entry.map_err(|error| format!("read directory entry: {error}"))?;
            let path = entry.path();
            if path.is_dir() {
                walk(&path, output)?;
            } else if path.is_file() {
                output.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(root, &mut files)?;
    files.sort();
    Ok(files)
}

fn fnv1a_continue(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

