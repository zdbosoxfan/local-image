#!/usr/bin/env python3
"""Download the ten pinned CC0 demosaic reference files, only into target/.
All URLs/checksums/licences are recorded in the checked TSV; no client data.
"""
from pathlib import Path
import csv
from concurrent.futures import ThreadPoolExecutor
from pinned_fetch import fetch_pinned
root=Path(__file__).resolve().parents[1]
out=root/'target/demosaic-corpus';out.mkdir(parents=True,exist_ok=True)
rows=list(csv.DictReader((root/'crates/lc-raw/tests/fixtures/demosaic-corpus.tsv').open(),delimiter='\t'))
def fetch(row):
    if row['licence']!='CC0-1.0':raise RuntimeError(f"{row['file']}: licence {row['licence']} is not CC0-1.0")
    fetch_pinned(row['url'],out/row['file'],row['source_sha256'])
    print(row['id'],row['model'],'CC0 verified',flush=True)
with ThreadPoolExecutor(max_workers=3) as pool:list(pool.map(fetch,rows))
