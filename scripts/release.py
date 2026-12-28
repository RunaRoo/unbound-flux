"""Build what players download: releases/<version>/ with a zip per platform.

    python scripts/release.py                    # every platform in platforms.py
    python scripts/release.py windows-x64        # only these
    python scripts/release.py --java             # also the experimental jar
    python scripts/release.py --try linux-arm64  # only compile

The version is Cargo.toml's. Refuses to run with uncommitted code, so that the
commit in `unbound-flux --version` is the code that was built. Holds no game
files.
"""
import argparse, hashlib, re, shutil, subprocess, sys, zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path[:0] = [str(ROOT / "jvm")]
from build import without_folders
from platforms import PLATFORMS, cargo_environment

GUIDE = """Unbound: Flux {version}
A server for Starbound 1.4.4, written in Rust. Players join with the normal game.

START
  1. Copy packed.pak from your own Starbound (steamapps/common/Starbound/assets)
     into the "assets" folder here. Flux contains no game files.
  2. Put server mods (.pak) into "mods". Optional.
  3. Run {start}.
  4. In Starbound, turn on "Allow Assets Mismatch" in the options.
  5. New character: tick "Skip intro mission", the intro is broken in this version.
  6. Join Game, address of this PC, port 21025.

{linux}GOOD TO KNOW
  - Settings are in config/flux.toml. "help" in the console lists the commands.
  - "admin <player>" in the console lets a player switch admin mode with /admin.
  - Worlds and characters on the server are in "storage". Make backups of it.
  - Logs are in "logs", script problems of mods in logs/lua-errors.txt.
  - Two example plugins are in examples/plugins. Copy one into "plugins" to use it.
  - This is an alpha version. "version" in the console tells which one, please add
    that line to every bug report.

Not an official Starbound product. Not made by or connected with Chucklefish.
Starbound is a trademark of its owner. You need your own copy of the game.
"""

LINUX = """  Needs glibc 2.28 or newer (Debian 10, Ubuntu 18.10). If start.sh is not allowed
  to run: chmod +x start.sh unbound-flux

"""

def run(*command, env=None):
    subprocess.run(command, cwd=ROOT, check=True, env=env)

def output(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf8").stdout

def third_party_licenses(target):
    """Every crate in the exe with its license texts, as their licenses ask."""
    import json
    lines = output("cargo", "tree", "--offline", "-e", "normal", "--prefix", "none", "-f", "{p}", "--target", target)
    used = {tuple(line.replace(" (*)", "").split()[:2]) for line in lines.splitlines() if line.strip()}
    packages = json.loads(output("cargo", "metadata", "--offline", "--format-version", "1", "--filter-platform", target))["packages"]
    parts, missing = ["Flux contains these open source packages.\n"], []
    for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
        if (package["name"], "v" + package["version"]) not in used or package["name"] == "unbound-flux":
            continue
        folder = Path(package["manifest_path"]).parent
        texts = [f for f in sorted(folder.iterdir()) if f.is_file() and re.match(r"(?i)(licen[cs]e|copying|notice|unlicense)", f.name)]
        if not texts:
            missing.append(package["name"])
        parts.append("=" * 78 + f"\n{package['name']} {package['version']}: {package['license']}\n{package.get('repository') or ''}\n")
        parts += [f"--- {f.name}\n{f.read_text('utf8', 'replace').strip()}\n" for f in texts]
    rust = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    parts.append("=" * 78 + "\nEndive 1.3.1 (only in the Java build): Apache-2.0\nhttps://github.com/bytecodealliance/endive\n")
    parts.append((rust / "licenses/Apache-2.0.txt").read_text("utf8"))
    return "\n".join(parts), missing

def write_zip(folder):
    archive = folder.with_name(folder.name + ".zip")
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as out:
        for path in sorted(folder.rglob("*")):
            name = (Path(folder.name) / path.relative_to(folder)).as_posix()
            if path.name in ("start.sh", "unbound-flux"):   # Linux needs to be told that these are programs
                entry = zipfile.ZipInfo.from_file(path, name)
                entry.create_system, entry.external_attr, entry.compress_type = 3, 0o100755 << 16, zipfile.ZIP_DEFLATED
                out.writestr(entry, path.read_bytes(), compresslevel=9)
            else:
                out.write(path, name)
    return archive

def package(folder, version, program, start, licenses, program_name=None, linux=False):
    start_name, newline = ("start.sh", "\n") if linux else ("start.bat", "\r\n")
    for name in ("assets", "mods", "plugins", "examples/plugins"):
        (folder / name).mkdir(parents=True)
    shutil.copy2(program, folder / (program_name or program.name))
    (folder / start_name).write_text(start, "ascii", newline=newline)
    (folder / "README.txt").write_text(GUIDE.format(version=version, start=start_name, linux=LINUX if linux else ""), "utf8", newline=newline)
    (folder / "assets" / "put packed.pak here.txt").write_text(
        "Copy packed.pak from your own Starbound: steamapps/common/Starbound/assets\n", "utf8", newline=newline)
    (folder / "THIRD_PARTY_LICENSES.txt").write_text(licenses, "utf8")
    rust = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    shutil.copy2(rust / "COPYRIGHT-library.html", folder / "THIRD_PARTY_RUST_LIBRARY.html")
    for name in ("LICENSE.txt", "NOTICE.txt", "CHANGELOG.md"):
        shutil.copy2(ROOT / name, folder / name)
    for plugin in (ROOT / "experimental/plugins").iterdir():
        shutil.copytree(plugin, folder / "examples" / "plugins" / plugin.name)
    return write_zip(folder)

def main():
    options = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    options.add_argument("platforms", nargs="*", metavar="platform", help="of: " + ", ".join(PLATFORMS))
    options.add_argument("--try", dest="compile_only", action="store_true", help="only compile, make no release")
    options.add_argument("--java", action="store_true", help="also package Endeavour, the jar (jvm/build.py)")
    options = options.parse_args()
    platforms = options.platforms or list(PLATFORMS)
    if unknown := set(platforms) - set(PLATFORMS):
        sys.exit(f"unknown: {unknown}; there are {', '.join(PLATFORMS)}")
    targets = [part for platform in platforms for part in ("--target", PLATFORMS[platform][0])]
    build = ["cargo", "build", "--release", "--locked", "--offline", "--keep-going", "--bin", "unbound-flux", *targets]
    env = cargo_environment(ROOT / "target/platforms", platforms, without_folders())
    if options.compile_only:
        return run(*build, env=env)
    if output("git", "status", "--porcelain", "--untracked-files=no"):
        sys.exit("There are uncommitted changes. Commit first: the version names the commit.")
    version = re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text("utf8"), re.M).group(1)
    releases = ROOT / "releases" / version
    for name in platforms + ["endeavour-java"] * options.java:
        if (releases / f"flux-{version}-{name}").exists():
            sys.exit(f"{releases} has {name} already. Move it away or raise the version in Cargo.toml.")
    # Side by side: they have their own target folders.
    java = subprocess.Popen([sys.executable, "jvm/build.py"], cwd=ROOT) if options.java else None
    run(*build, env=env)
    for platform in platforms:
        target, linux = PLATFORMS[platform][0], platform.startswith("linux")
        licenses, missing = third_party_licenses(target)
        if missing:
            print(platform, "no license file in the package (the name of the license is listed):", ", ".join(missing))
        start = '#!/bin/sh\ncd "$(dirname "$0")" && exec ./unbound-flux "$@"\n' if linux else '@echo off\ncd /d "%~dp0"\nunbound-flux.exe %*\npause\n'
        program = ROOT / "target" / target / "release" / ("unbound-flux" if linux else "unbound-flux.exe")
        package(releases / f"flux-{version}-{platform}", version, program, start, licenses, linux=linux)
    if options.java:
        if java.wait() != 0:
            sys.exit("the Java build failed")
        licenses, _ = third_party_licenses(PLATFORMS["windows-x64"][0])
        package(releases / f"flux-{version}-endeavour-java", version, ROOT / "target-wasm/unbound-flux.jar",
            '@echo off\nrem Java 11 or newer, 64 bit. Memory limit: for example java -Xmx4G -jar ...\n'
            'cd /d "%~dp0"\njava -jar flux-' + version + '.jar %*\npause\n', licenses, f"flux-{version}.jar")
    sums = "".join(f"{hashlib.sha256(a.read_bytes()).hexdigest()}  {a.name}\n" for a in sorted(releases.glob("*.zip")))
    (releases / "SHA256SUMS.txt").write_text(sums, "ascii", newline="\n")
    print(sums, end="")

if __name__ == "__main__":
    main()
