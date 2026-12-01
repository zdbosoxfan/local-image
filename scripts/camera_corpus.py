#!/usr/bin/env python3
"""Download and audit every CC0 raw.pixls.us repository sample, pinned by the repository's SHA-256.
One bounded audit process at a time; four streaming download workers. All photos stay in target/.
Run after building camdata_audit with --features testgen. --download-only skips the decoder audit.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
from pathlib import Path
import subprocess
import time
from pinned_fetch import fetch_pinned, rawpixls_cc0, sha256_file

root = Path(__file__).resolve().parents[1]
work = root / 'target/camdata-corpus'
raw = work / 'raw'
raw.mkdir(parents=True, exist_ok=True)
# A frame with at least this many fully clipped histogram bins is a highlight candidate.
CLIPPED_BINS = 100
HIGHLIGHT_RENDERS = 20
p = argparse.ArgumentParser(description=__doc__)
p.add_argument('--download-only', action='store_true')
p.add_argument('--audit-only', action='store_true')
p.add_argument('--refresh-listing', action='store_true', help='download the raw.pixls.us listing again')
a = p.parse_args()
listing = root / 'target/camdata-reference/rawpixls-repository.json'
entries = []
for row, sample in rawpixls_cc0(listing, refresh=a.refresh_listing):
    ext = sample['url'].rsplit('.', 1)[-1].lower()
    entries.append({'id': sample['id'], 'make': row[0], 'model': row[1], 'mode': row[2], 'url': sample['url'],
                    'sha256': sample['sha256'], 'file': f'{sample["id"]}.{ext}', 'license': 'CC0-1.0'})
(work / 'manifest.json').write_text(json.dumps(entries, indent=2)+'\n')
listed = time.strftime('%Y-%m-%d', time.localtime(listing.stat().st_mtime))
print(f'raw.pixls.us listing from {listed}: {len(entries)} CC0 samples (--refresh-listing to update)', flush=True)


def fetch(e):
    dest = raw / e['file']
    if dest.exists():
        if sha256_file(dest) == e['sha256']:
            return e, None
        dest.unlink()
    reuse = root / 'target/rawdecode' / e['file']
    if not reuse.exists():
        reuse = reuse.with_name(e['file'].upper())
    error = None
    for attempt in range(3):
        try:
            fetch_pinned(e['url'], dest, e['sha256'], reuse=reuse)
            return e, None
        except Exception as exc:
            error = str(exc)
            time.sleep(1+attempt)
    return e, error


failures = []
if not a.audit_only:
    with ThreadPoolExecutor(max_workers=4) as pool:
        for i, future in enumerate(as_completed(pool.submit(fetch, e) for e in entries), 1):
            e, error = future.result()
            if error:
                failures.append({'entry': e, 'error': error})
            if i % 20 == 0 or error:
                print(f'download {i}/{len(entries)}: {len(failures)} errors', flush=True)
    (work / 'download-errors.json').write_text(json.dumps(failures, indent=2)+'\n')
if a.download_only:
    raise SystemExit(bool(failures))
audit = work / 'camdata_audit'
if not audit.exists():
    raise RuntimeError('Build camdata_audit --features testgen, then copy its executable into target/camdata-corpus/')
probe = subprocess.run([str(audit)], capture_output=True, text=True, check=True)
if 'Run with --features testgen' in probe.stderr:
    raise RuntimeError('The audit executable was built without testgen; rebuild and copy the correct executable')
prior = {}
result = work / 'levels.jsonl'
if result.exists():
    for line in result.read_text().splitlines():
        r = json.loads(line)
        prior[r['entry']['id']] = r
with result.open('a') as out:
    for i, e in enumerate(entries, 1):
        if e['id'] in prior or not (raw/e['file']).exists():
            continue
        try:
            r = subprocess.run([str(audit), '--levels-only', str(raw/e['file'])], capture_output=True, text=True, timeout=180)
            record = json.loads(r.stdout.splitlines()[-1]) if r.returncode == 0 else {'status': 'audit_error', 'error': r.stderr[-2000:]}
        except Exception as exc:
            record = {'status': 'audit_error', 'error': str(exc)}
        record['entry'] = e
        out.write(json.dumps(record)+'\n')
        out.flush()
        if i % 20 == 0 or record['status'] != 'ok':
            print(f'audit {i}/{len(entries)}: {record["status"]} {e["make"]} {e["model"]}', flush=True)
# Render a reproducible heavily clipped set from the level census.
records = [json.loads(line) for line in result.read_text().splitlines()]
candidates = sorted((r for r in records if r.get('fully_clipped_bins', 0) >= CLIPPED_BINS and r['status'] == 'ok' and not r['entry']['file'].endswith('.dng')),
                    key=lambda r: (-r['fully_clipped_bins'], int(r['entry']['id'])))
selected = []
with (work/'highlights.jsonl').open('w') as out:
    for r in candidates:
        process = subprocess.run([str(audit), str(raw/r['entry']['file'])], capture_output=True, text=True, timeout=180)
        if process.returncode:
            raise RuntimeError(process.stderr)
        record = json.loads(process.stdout.splitlines()[-1])
        if record.get('fully_clipped_bins', 0) < CLIPPED_BINS or 'after_full' not in record:
            continue
        selected.append(r)
        record['entry'] = r['entry']
        out.write(json.dumps(record)+'\n')
        out.flush()
        print(f'highlights: {r["entry"]["id"]}', flush=True)
        if len(selected) == HIGHLIGHT_RENDERS:
            break
print(f'complete: {len(records)} level records, {len(selected)} clipped renders, {len(failures)} download errors', flush=True)
