#!/usr/bin/env python3
"""Verify that Flux's explicit Rust-only distribution graph contains no native build toolchain.

`libc` is intentionally not rejected: it is a Rust crate containing platform ABI
bindings. This audit rejects crates that compile or discover native C/C++/Lua
code in the selected Cargo graph.
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

PURE_FEATURES = "runtime-tokio,rustlua"
NATIVE_GRAPH_PACKAGES = {
    "bindgen",
    "cc",
    "cmake",
    "lua-src",
    "luajit-src",
    "mlua",
    "mlua-sys",
    "pkg-config",
    "system-deps",
    "ulua-sys",
    "vcpkg",
}


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Fail when the pure-Rust Flux feature graph selects native build dependencies."
    )
    parser.add_argument(
        "--manifest-path",
        default="Cargo.toml",
        help="Cargo manifest to inspect (default: Cargo.toml)",
    )
    parser.add_argument(
        "--target",
        help="Optional Rust target triple. Audit the graph exactly as Cargo resolves it for that target.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    cargo = shutil.which("cargo")
    if cargo is None:
        print("error: cargo is not installed or is not on PATH", file=sys.stderr)
        return 2

    manifest = Path(args.manifest_path).resolve()
    if not manifest.is_file():
        print(f"error: Cargo manifest does not exist: {manifest}", file=sys.stderr)
        return 2

    command = [
        cargo,
        "tree",
        "--locked",
        "--manifest-path",
        str(manifest),
        "--no-default-features",
        "--features",
        PURE_FEATURES,
        "--edges",
        "normal,build",
        "--prefix",
        "none",
        "--format",
        "{p}",
    ]
    if args.target:
        command.extend(["--target", args.target])

    result = subprocess.run(command, text=True, capture_output=True, check=False)
    if result.returncode != 0:
        sys.stderr.write(result.stderr)
        return result.returncode

    selected = set()
    for line in result.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        selected.add(line.split(maxsplit=1)[0])

    offenders = sorted(selected & NATIVE_GRAPH_PACKAGES)
    target = args.target or "host"
    print(f"Flux dependency audit target: {target}")
    print(f"Selected packages: {len(selected)}")
    print("Feature set: runtime-tokio,rustlua")
    print(f"libc selected: {'yes (Rust ABI bindings; allowed)' if 'libc' in selected else 'no'}")

    if offenders:
        print("Native build dependencies selected:", file=sys.stderr)
        for package in offenders:
            print(f"  - {package}", file=sys.stderr)
        return 1

    print("Native C/C++/vendored-Lua build dependencies selected: none")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
