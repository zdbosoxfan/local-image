"""Shared by the reference-sample scripts: SHA-256-pinned downloads and raw.pixls.us repository rows.

Every write goes through `<name>.part` and a rename, so an interrupted run never leaves a partial file.
"""
import hashlib
import html
import json
import re
import shutil
import urllib.parse
import urllib.request

RAWPIXLS_REPOSITORY = 'https://raw.pixls.us/json/getrepository.php'
CC0 = 'publicdomain/zero/1.0/'
TIMEOUT = 120


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open('rb') as f:
        while chunk := f.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def open_url(url):
    """Open `url`, which may hold spaces; existing %XX escapes are kept."""
    request = urllib.request.Request(urllib.parse.quote(url, safe=':/%'),
                                     headers={'User-Agent': 'LocalImage-reference-fetch'})
    return urllib.request.urlopen(request, timeout=TIMEOUT)


def read_pinned(url, sha256):
    with open_url(url) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != sha256:
        raise RuntimeError(f'{url}: source SHA-256 mismatch')
    return data


def write_atomic(path, data):
    part = path.with_name(path.name + '.part')
    part.write_bytes(data)
    part.replace(path)


def download_pinned(url, dest, sha256):
    """Stream `url` into `dest`, replacing it only when the download matches `sha256`."""
    part = dest.with_name(dest.name + '.part')
    digest = hashlib.sha256()
    with open_url(url) as response, part.open('wb') as out:
        while chunk := response.read(1024 * 1024):
            digest.update(chunk)
            out.write(chunk)
    if digest.hexdigest() != sha256:
        part.unlink()
        raise RuntimeError(f'{url}: source SHA-256 mismatch')
    part.replace(dest)


def fetch_pinned(url, dest, sha256, reuse=None):
    """Make `dest` hold the file with `sha256`: keep a verified copy, else copy `reuse` if it matches, else download.

    An existing `dest` with another hash is an error, never silently replaced.
    """
    if dest.exists():
        if sha256_file(dest) != sha256:
            raise RuntimeError(f'{dest}: cached SHA-256 mismatch')
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    if reuse is not None and reuse.exists() and sha256_file(reuse) == sha256:
        part = dest.with_name(dest.name + '.part')
        shutil.copyfile(reuse, part)
        part.replace(dest)
        return
    download_pinned(url, dest, sha256)


def rawpixls_cc0(snapshot, refresh=False):
    """Yield `(row, sample)` for each CC0 entry of the raw.pixls.us repository listing cached at `snapshot`.

    The listing is downloaded when `snapshot` is missing or `refresh` is set. `row` is the listing's
    column list; `sample` holds the file's `id`, unescaped `url` and `sha256`.
    """
    if refresh or not snapshot.exists():
        snapshot.parent.mkdir(parents=True, exist_ok=True)
        with open_url(RAWPIXLS_REPOSITORY) as response:
            write_atomic(snapshot, response.read())
    for row in json.loads(snapshot.read_text())['data']:
        if CC0 not in row[5]:
            continue
        link = re.search(r'''href=(['"])(.+?)\1''', row[7])
        url = html.unescape(link[2]) if link else ''
        file_id = re.search(r'getfile\.php/(\d+)/', url)
        checksum = re.search(r'''title=['"]sha256 Checksum['"]>([0-9a-f]{64})''', row[7])
        if not (file_id and checksum):
            raise RuntimeError(f'unrecognised raw.pixls.us row: {row[:3]}')
        yield row, {'id': file_id[1], 'url': url, 'sha256': checksum[1]}
