#!/usr/bin/env python3
"""Cache a bounded, SHA256-verified CC0 Sony body/variant selection under target/.

The complete public CC0 Sony inventory is also written to inventory.tsv.
Reference unpacking invokes the existing out-of-build LibRaw harness; no cargo or GUI.
"""
import argparse
import csv
from pathlib import Path
import urllib.parse
from pinned_fetch import fetch_pinned, rawpixls_cc0
from raw_decoder_comparison import libraw_reference

ROOT = Path(__file__).resolve().parents[1]
# A small representative sample covers each requested body and each major codec/size.
DEFAULT_IDS = ['2414', '3480', '2418', '4466', '6929', '6930', '6935', '8847',
               '7828', '6237', '5418', '3989', '7362', '1971', '5811', '2647', '3221', '2346', '3255', '8845', '8846']
FIELDS = ['id', 'file', 'make', 'model', 'variant', 'sha256', 'url']


def write_tsv(path, rows):
    with path.open('w') as f:
        writer = csv.DictWriter(f, fieldnames=FIELDS, delimiter='\t', lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ids', nargs='*', default=DEFAULT_IDS)
    parser.add_argument('--cache', type=Path, default=ROOT / 'target/sony-compare')
    parser.add_argument('--references', action='store_true')
    args = parser.parse_args()
    cache = args.cache.resolve()
    if not cache.is_relative_to((ROOT / 'target').resolve()):
        raise ValueError("reference files must stay under this worktree's target/")
    cache.mkdir(parents=True, exist_ok=True)
    with (ROOT / 'crates/lc-raw/tests/fixtures/sony-excellence-samples.tsv').open() as f:
        pinned = {row['id']: row for row in csv.DictReader(f, delimiter='\t')}
    rows = []
    for record, sample in rawpixls_cc0(cache / 'samples.json'):
        if record[0] != 'Sony':
            continue
        suffix = Path(urllib.parse.urlparse(sample['url']).path).suffix
        rows.append(dict(zip(FIELDS, [sample['id'], sample['id'] + suffix, record[0], record[1],
                    (record[2] + ' ' + record[4]).strip(), sample['sha256'], sample['url']])))
    chosen = [pinned.get(r['id'], r) for r in rows if r['id'] in args.ids]
    write_tsv(cache / 'inventory.tsv', rows)
    if set(args.ids) - {r['id'] for r in chosen}:
        raise RuntimeError('Requested ID absent from current CC0 Sony inventory')
    write_tsv(cache / 'manifest.tsv', chosen)
    for row in chosen:
        fetch_pinned(row['url'], cache / row['file'], row['sha256'])
        print(row['id'], row['model'], row['variant'], flush=True)
    if args.references:
        libraw_reference(cache, chosen)


if __name__ == '__main__':
    main()
