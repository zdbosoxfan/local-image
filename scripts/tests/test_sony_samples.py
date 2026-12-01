"""sony_samples.py selection, exercised with a stubbed inventory and no downloads."""
import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

SCRIPTS = Path(__file__).parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location('sony_samples', SCRIPTS / 'sony_samples.py')
sony_samples = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sony_samples)

FIXTURE = 'crates/lc-raw/tests/fixtures/sony-excellence-samples.tsv'


class SonySamplesTests(unittest.TestCase):
    def test_unknown_id_leaves_no_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / FIXTURE).parent.mkdir(parents=True)
            (root / FIXTURE).write_text('\t'.join(sony_samples.FIELDS) + '\n')
            cache = root / 'target/sony-compare'
            inventory = [(['Sony', 'ILCE-7M3', '14bit', '', 'compressed'],
                          {'id': '2414', 'url': 'https://example.invalid/2414.ARW', 'sha256': 'ab' * 32})]
            argv = ['sony_samples.py', '--ids', '2414', '9999', '--cache', str(cache)]
            with mock.patch.object(sony_samples, 'ROOT', root), \
                    mock.patch.object(sony_samples, 'rawpixls_cc0', return_value=inventory), \
                    mock.patch.object(sony_samples, 'fetch_pinned') as fetch, \
                    mock.patch.object(sys, 'argv', argv):
                with self.assertRaisesRegex(RuntimeError, 'Requested ID absent'):
                    sony_samples.main()
            fetch.assert_not_called()
            self.assertFalse((cache / 'manifest.tsv').exists())
            self.assertTrue((cache / 'inventory.tsv').exists())


if __name__ == '__main__':
    unittest.main()
