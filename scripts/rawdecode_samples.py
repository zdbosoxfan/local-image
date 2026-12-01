#!/usr/bin/env python3
"""Fetch only the SHA-256-pinned CC0 files in the rawler update contract into target/rawdecode."""
import argparse
import csv
from pathlib import Path
from pinned_fetch import fetch_pinned

ROOT = Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser(description=__doc__)
p.add_argument("ids", nargs="*", help="optional raw.pixls.us IDs; default: all contract files")
p.add_argument("--output", type=Path, default=ROOT / "target/rawdecode")
a = p.parse_args()
a.output.mkdir(parents=True, exist_ok=True)
with (ROOT / "crates/lc-raw/tests/fixtures/rawler-contract.tsv").open() as f:
    for row in csv.DictReader(f, delimiter="\t"):
        if a.ids and row["id"] not in a.ids:
            continue
        fetch_pinned(row["url"], a.output / row["file"], row["source_sha256"])
        print(f"{row['id']}: {row['make']} {row['model']} {row['variant']} verified", flush=True)
