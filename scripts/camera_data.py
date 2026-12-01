#!/usr/bin/env python3
"""Verify (default) or restore (--fetch) whole, pinned camera data. Never rewrites upstream files."""
import argparse
import json
from pathlib import Path
from pinned_fetch import download_pinned, sha256_file

root = Path(__file__).resolve().parents[1] / "crates/lc-raw/data/cameras"
p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--fetch", action="store_true")
a = p.parse_args()
for entry in json.loads((root / "manifest.json").read_text()):
    path = root / entry["file"]
    if a.fetch:
        url = f'https://raw.githubusercontent.com/{entry["repository"]}/{entry["revision"]}/{entry["path"]}'
        download_pinned(url, path, entry["sha256"])
    elif sha256_file(path) != entry["sha256"]:
        raise RuntimeError(f'{path.name}: local hash mismatch')
    print(f'{path.name}: verified {entry["revision"]}')
