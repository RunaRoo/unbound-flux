"""The platforms that releases are made for, and how cargo reaches them from a Windows PC.

Windows needs Visual Studio's C++ tools for x64/x86 and for ARM64. Linux is
linked with zig (https://ziglang.org), against glibc 2.28: Debian 10, Ubuntu
18.10, RHEL 8 and everything newer. Magma's scripts/release.py uses this too.
"""
import os, subprocess, sys
from pathlib import Path

GLIBC = "2.28"
# Name in the zip -> (Rust target, zig target or None)
PLATFORMS = {
    "windows-x64": ("x86_64-pc-windows-msvc", None),
    "windows-x32": ("i686-pc-windows-msvc", None),
    "windows-arm64": ("aarch64-pc-windows-msvc", None),
    "linux-x64": ("x86_64-unknown-linux-gnu", f"x86_64-linux-gnu.{GLIBC}"),
    "linux-x32": ("i686-unknown-linux-gnu", f"x86-linux-gnu.{GLIBC}"),
    "linux-arm64": ("aarch64-unknown-linux-gnu", f"aarch64-linux-gnu.{GLIBC}"),
}

# zig has no such option (its linker rejects the name).
UNKNOWN_TO_ZIG = "-Wl,--fix-cortex-a53-843419"
ZIG_LINK = """import subprocess, sys
from pathlib import Path
arguments = [a for a in sys.argv[2:] if a != UNKNOWN]
for a in arguments:
    if a.startswith("@"):
        file = Path(a[1:])
        file.write_bytes(b"\\n".join(l for l in file.read_bytes().splitlines() if l.strip(b'"') != UNKNOWN.encode()))
sys.exit(subprocess.run(["zig", "cc", "-target", sys.argv[1], *arguments]).returncode)
""".replace("UNKNOWN", repr(UNKNOWN_TO_ZIG))

def visual_studio(platform):
    """The environment that vcvarsall.bat makes for this platform."""
    where = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    part = "ARM64" if platform.endswith("arm64") else "x86.x64"
    found = subprocess.run([str(where), "-latest", "-products", "*", "-requires", f"Microsoft.VisualStudio.Component.VC.Tools.{part}",
        "-property", "installationPath"], check=True, capture_output=True, text=True).stdout.strip()
    if not found:
        sys.exit(f"{platform}: Visual Studio's C++ tools for {part} are not installed")
    kind = {"windows-x64": "x64", "windows-x32": "x64_x86", "windows-arm64": "x64_arm64"}[platform]
    text = subprocess.run(f'"{found}\\VC\\Auxiliary\\Build\\vcvarsall.bat" {kind} >nul && set', shell=True, check=True,
        capture_output=True, text=True, errors="replace").stdout
    # Names in capitals: Windows ignores their case, a dict does not.
    return {k.upper(): v for k, v in (line.split("=", 1) for line in text.splitlines() if "=" in line)}

def cargo_environment(folder, platforms, remap=()):
    """Environment for `cargo build --target` of these platforms; writes the linker wrappers into `folder`."""
    env = dict(os.environ)
    folder = Path(folder)
    folder.mkdir(parents=True, exist_ok=True)
    script = folder / "zig-link.py"
    script.write_text(ZIG_LINK, "ascii")
    for name in platforms:
        target, zig = PLATFORMS[name]
        key = "CARGO_TARGET_" + target.upper().replace("-", "_")
        flags = list(remap)
        wrapper = folder / f"link-{name}.bat"
        if zig:
            wrapper.write_text(f'@"{sys.executable}" -I "{script}" {zig} %*\n', "utf8", newline="\r\n")
        else:
            tools = visual_studio(name)
            linker = Path(tools["VCTOOLSINSTALLDIR"]) / "bin/HostX64" / tools["VSCMD_ARG_TGT_ARCH"] / "link.exe"
            # The folder of the x64 linker holds the DLLs of the cross linkers.
            wrapper.write_text(f'@set "LIB={tools["LIB"]}"\n@set "PATH={linker.parent.parent / "x64"};%PATH%"\n@"{linker}" %*\n', "utf8", newline="\r\n")
            # The C runtime inside the exe: nothing to install first.
            flags.append("-Ctarget-feature=+crt-static")
            if name == "windows-x32":   # 4 GB of memory instead of 2, like Vanilla's x32 build
                flags.append("-Clink-arg=/LARGEADDRESSAWARE")
        env[key + "_LINKER"] = str(wrapper)
        env[key + "_RUSTFLAGS"] = " ".join(flags)
    return env
