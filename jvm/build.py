#!/usr/bin/env python3
"""Flux as a Java program: Rust -> WebAssembly -> class files -> one jar.

    python jvm/build.py                      target-wasm/unbound-flux.jar
    java -jar target-wasm/unbound-flux.jar

Needs a JDK (11 or newer; the jar runs on Java 11 or newer) and `rustup target add wasm32-wasip1-threads`. The Endive
jars are fetched once from Maven Central and checked against the hashes below.
"""
import argparse, hashlib, os, pathlib, shutil, subprocess, sys, urllib.request, zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = ROOT / "target-wasm"
TRIPLE = "wasm32-wasip1-threads"
VERSION = "1.3.1"
TRANSLATOR = "build-time-compiler-cli-experimental"
JARS = {  # SHA-256
    "build-time-compiler-cli-experimental": "7274ff1776a39459f80b2f55057ff0410db22bf3567caf9b2f6ba4f88202208c",
    "runtime": "d9889352be59100bcdd6ecc698ee7dc0ab3a5722f370b64905f320958796741c",
    "wasm": "eed805eb469f3cc52d02228908a4fcccb95a6518c0bd3ad202fd0d3077a37737",
    "wasi": "a85bfdf2dcf45e5adbaeb0913fc7615f1d6d3a9721405a926ca711d0e89f94ba",
    "log": "e3e5e25929e943c8100b79951e6fc96c58f03cc75a8abb419d19c8fade071bb9",
}
# All that a 32-bit address reaches, less one page (the end must be an address
# too). What the server really gets is Java's -Xmx.
MEMORY = 2**32 - 65536
STACK = 8 << 20
RUSTFLAGS = ["-Ctarget-feature=+atomics,+bulk-memory",
             f"-Clink-arg=-zstack-size={STACK}", f"-Clink-arg=--max-memory={MEMORY}"]

# Java only interprets methods over 8000 bytes, and --method-splitting misses a
# few. Unrolled SHA-256 is one: every stored sector was 100 times slower.
SMALL = ["sha2"]


def without_folders():
    """Compiler options that keep this PC's folder names out of panic messages."""
    home = pathlib.Path.home()
    return [f"--remap-path-prefix={folder}={name}" for folder, name in [
        (os.environ.get("RUSTUP_HOME", home / ".rustup"), "rustup"),
        (os.environ.get("CARGO_HOME", home / ".cargo"), "cargo"), (ROOT, "flux")]]


def endive(name):
    path = TARGET / "endive" / f"{name}-{VERSION}.jar"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        url = f"https://repo1.maven.org/maven2/run/endive/{name}/{VERSION}/{path.name}"
        print("fetching", url)
        with urllib.request.urlopen(url) as reply:
            path.write_bytes(reply.read())
    if hashlib.sha256(path.read_bytes()).hexdigest() != JARS[name]:
        sys.exit(f"{path} does not have the expected contents; delete it and try again")
    return path


def run(*command, **options):
    subprocess.run([str(part) for part in command], check=True, **options)


def unsigned_addresses(classes):
    """The translated code takes a base address over 2 GB for an overflow and
    drops the offset. Turn `base < 0 ? base : base + offset` into the sum."""
    path = classes / "fluxjvm" / "ProgramMachineShaded.class"
    code = path.read_bytes()
    before, after = bytes.fromhex("1a9c00071aa700061a1b60ac"), bytes.fromhex("1a9c0007000000001a1b60ac")
    if code.count(before) != 1:
        sys.exit("ProgramMachineShaded.getAddr is not as expected; was the translator updated?")
    path.write_bytes(code.replace(before, after))


def package(wasm, jar):
    """Translate one WebAssembly program and pack it with the Java host."""
    work = TARGET / "java" / jar.stem
    shutil.rmtree(work, ignore_errors=True)
    classes = work / "classes"
    classes.mkdir(parents=True)
    with open(work / "translate.log", "w") as log:
        run("java", "-jar", endive(TRANSLATOR), "--prefix", "fluxjvm.Program", "--source-dir", work / "src",
            "--class-dir", classes, "--wasm-dir", classes, "--method-splitting", "--interpreter-fallback", "WARN",
            wasm, stdout=log, stderr=log)
    unsigned_addresses(classes)
    libraries = [endive(name) for name in JARS if name != TRANSLATOR]
    sources = [*(work / "src").rglob("*.java"), *(ROOT / "jvm" / "host").rglob("*.java")]
    run("javac", "--release", "11", "-cp", os.pathsep.join(map(str, [classes, *libraries])), "-d", classes, *sources)
    with zipfile.ZipFile(jar, "w", zipfile.ZIP_DEFLATED) as out:
        out.writestr("META-INF/MANIFEST.MF", "Manifest-Version: 1.0\r\nMain-Class: fluxjvm.Main\r\n\r\n")
        for path in sorted(p for p in classes.rglob("*") if p.is_file()):
            out.write(path, path.relative_to(classes).as_posix())
        for library in libraries:
            with zipfile.ZipFile(library) as source:
                for name in source.namelist():
                    if name.startswith("run/") and not name.endswith("/"):
                        out.writestr(name, source.read(name))
    print(f"{jar} ({jar.stat().st_size >> 20} MB)")


def main():
    options = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    options.add_argument("--jobs", type=int, default=os.cpu_count() // 2)
    options = options.parse_args()
    environment = {**os.environ, "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(RUSTFLAGS + without_folders())}
    cargo = ["cargo", "build", "--release", "--target", TRIPLE, "--target-dir", TARGET, "-j", options.jobs]
    for crate in SMALL:
        cargo += ["--config", f'profile.release.package.{crate}.opt-level="s"']
    run(*cargo, "--locked", "--bin", "unbound-flux", "--no-default-features", "--features", "jvm-dist,rustlua",
        cwd=ROOT, env=environment)
    package(TARGET / TRIPLE / "release/unbound-flux.wasm", TARGET / "unbound-flux.jar")


if __name__ == "__main__":
    main()
