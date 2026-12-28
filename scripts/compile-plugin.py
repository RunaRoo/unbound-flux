#!/usr/bin/env python3
"""Build a deterministic Flux .plugin bundle from a plugin directory."""
from pathlib import Path
import argparse, zipfile

parser = argparse.ArgumentParser()
parser.add_argument('source', type=Path)
parser.add_argument('-o', '--output', type=Path)
args = parser.parse_args()
source = args.source.resolve()
if not (source / 'plugin.toml').is_file():
    raise SystemExit(f"missing {source / 'plugin.toml'}")
output = args.output or source.with_suffix('.plugin')
files = sorted(path for path in source.rglob('*') if path.is_file())
with zipfile.ZipFile(output, 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
    for path in files:
        relative = path.relative_to(source).as_posix()
        info = zipfile.ZipInfo(relative, date_time=(1980, 1, 1, 0, 0, 0))
        info.compress_type = zipfile.ZIP_DEFLATED
        info.external_attr = 0o644 << 16
        archive.writestr(info, path.read_bytes())
print(output)
