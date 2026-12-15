"""Reference-fetch helpers, exercised with file:// URLs and stubbed processes only."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).parents[1]))
import pinned_fetch  # noqa: E402
import raw_decoder_comparison  # noqa: E402

DATA = b'reference sample bytes'
SHA = hashlib.sha256(DATA).hexdigest()


class PinnedFetchTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.source = self.dir / 'source file.raw'
        self.source.write_bytes(DATA)
        self.url = self.source.as_uri()
        self.dest = self.dir / 'dest.raw'

    def leftovers(self):
        return sorted(p.name for p in self.dir.glob('*.part'))

    def test_matching_hash_writes_dest_without_part_file(self):
        pinned_fetch.fetch_pinned(self.url, self.dest, SHA)
        self.assertEqual(self.dest.read_bytes(), DATA)
        self.assertEqual(self.leftovers(), [])

    def test_missing_dest_folder_is_created(self):
        dest = self.dir / 'new' / 'folder' / 'dest.raw'
        pinned_fetch.fetch_pinned(self.url, dest, SHA)
        self.assertEqual(dest.read_bytes(), DATA)

    def test_wrong_hash_raises_and_leaves_no_dest(self):
        with self.assertRaisesRegex(RuntimeError, 'source SHA-256 mismatch'):
            pinned_fetch.fetch_pinned(self.url, self.dest, '0' * 64)
        self.assertFalse(self.dest.exists())
        self.assertEqual(self.leftovers(), [])

    def test_verified_dest_is_not_fetched_again(self):
        self.dest.write_bytes(DATA)
        pinned_fetch.fetch_pinned((self.dir / 'missing.raw').as_uri(), self.dest, SHA)
        self.assertEqual(self.dest.read_bytes(), DATA)

    def test_dest_with_other_hash_raises_and_is_kept(self):
        self.dest.write_bytes(b'truncated')
        with self.assertRaisesRegex(RuntimeError, 'cached SHA-256 mismatch'):
            pinned_fetch.fetch_pinned(self.url, self.dest, SHA)
        self.assertEqual(self.dest.read_bytes(), b'truncated')

    def test_matching_reuse_copy_is_used_instead_of_download(self):
        reuse = self.dir / 'previous.raw'
        reuse.write_bytes(DATA)
        pinned_fetch.fetch_pinned((self.dir / 'missing.raw').as_uri(), self.dest, SHA, reuse=reuse)
        self.assertEqual(self.dest.read_bytes(), DATA)

    def test_mismatched_reuse_copy_falls_back_to_download(self):
        reuse = self.dir / 'previous.raw'
        reuse.write_bytes(b'other bytes')
        pinned_fetch.fetch_pinned(self.url, self.dest, SHA, reuse=reuse)
        self.assertEqual(self.dest.read_bytes(), DATA)

    def test_download_pinned_replaces_an_existing_dest(self):
        self.dest.write_bytes(b'stale')
        pinned_fetch.download_pinned(self.url, self.dest, SHA)
        self.assertEqual(self.dest.read_bytes(), DATA)
        self.assertEqual(self.leftovers(), [])

    def test_read_pinned_checks_the_hash(self):
        self.assertEqual(pinned_fetch.read_pinned(self.url, SHA), DATA)
        with self.assertRaisesRegex(RuntimeError, 'source SHA-256 mismatch'):
            pinned_fetch.read_pinned(self.url, '0' * 64)


class RawPixlsRowTests(unittest.TestCase):
    def rows(self, data):
        with tempfile.TemporaryDirectory() as tmp:
            snapshot = Path(tmp) / 'repository.json'
            snapshot.write_text(json.dumps({'data': data}))
            return list(pinned_fetch.rawpixls_cc0(snapshot))

    def row(self, quote, licence='https://creativecommons.org/publicdomain/zero/1.0/'):
        link = (f'<a href={quote}https://raw.pixls.us/getfile.php/2414/nice/Sony - ILCE-7M3 &amp; co.ARW{quote}>file</a>'
                f'<span title={quote}sha256 Checksum{quote}>{"ab" * 32}</span>')
        return ['Sony', 'ILCE-7M3', '14bit', '', 'compressed', licence, '2019', link]

    def test_both_quote_styles_parse_the_same_sample(self):
        expected = {'id': '2414', 'url': 'https://raw.pixls.us/getfile.php/2414/nice/Sony - ILCE-7M3 & co.ARW',
                    'sha256': 'ab' * 32}
        for quote in ("'", '"'):
            [(row, sample)] = self.rows([self.row(quote)])
            self.assertEqual(sample, expected)
            self.assertEqual(row[1], 'ILCE-7M3')

    def test_non_cc0_rows_are_skipped(self):
        self.assertEqual(self.rows([self.row("'", licence='https://creativecommons.org/licenses/by-sa/4.0/')]), [])

    def test_refresh_replaces_a_cached_listing(self):
        with tempfile.TemporaryDirectory() as tmp:
            snapshot = Path(tmp) / 'repository.json'
            snapshot.write_text(json.dumps({'data': []}))
            current = Path(tmp) / 'current.json'
            current.write_text(json.dumps({'data': [self.row("'")]}))
            with mock.patch.object(pinned_fetch, 'RAWPIXLS_REPOSITORY', current.as_uri()):
                self.assertEqual(list(pinned_fetch.rawpixls_cc0(snapshot)), [])
                [(_, sample)] = pinned_fetch.rawpixls_cc0(snapshot, refresh=True)
            self.assertEqual(sample['id'], '2414')
            self.assertEqual(snapshot.read_bytes(), current.read_bytes())

    def test_unrecognised_cc0_row_is_an_error(self):
        broken = self.row("'")
        broken[7] = '<a>no link</a>'
        with self.assertRaisesRegex(RuntimeError, 'unrecognised raw.pixls.us row'):
            self.rows([broken])


class LibrawReferenceTests(unittest.TestCase):
    def test_harness_compiles_against_installed_headers_without_downloading(self):
        commands = []

        def run(args, **kwargs):
            commands.append(args)
            outputs = {'--modversion': '0.21.3\n', '--variable=libdir': '/opt/libraw/lib\n',
                       '--cflags': '-I/opt/libraw/include -L/opt/libraw/lib -lraw\n'}
            return subprocess.CompletedProcess(args, 0, stdout=outputs.get(args[1], '') if args[0] == 'pkg-config' else '')

        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(raw_decoder_comparison, 'ROOT', Path(tmp)), \
                mock.patch.object(raw_decoder_comparison.subprocess, 'run', run), \
                mock.patch('urllib.request.urlopen', side_effect=AssertionError('LibRaw headers were downloaded')):
            raw_decoder_comparison.libraw_reference(Path(tmp), [])
            self.assertEqual((Path(tmp) / 'libraw-version.txt').read_text(), '0.21.3\n')
        [compile_command] = [c for c in commands if c[0] == 'cc']
        self.assertEqual(compile_command[-5:], ['-I/opt/libraw/include', '-L/opt/libraw/lib', '-lraw', '-o', compile_command[-1]])
        self.assertIn('-Wl,-rpath,/opt/libraw/lib', compile_command)


if __name__ == '__main__':
    unittest.main()
