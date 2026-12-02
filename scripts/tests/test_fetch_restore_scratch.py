"""fetch_restore_scratch.py range reads, exercised with a stubbed urlopen and no downloads."""
import contextlib
import importlib.util
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import zipfile

SCRIPTS = Path(__file__).parents[1]
sys.path.insert(0, str(SCRIPTS))


class Stalled(Exception):
    """Stands in for the socket timeout; zipfile would swallow a real OSError as BadZipFile."""


class RangeReadTests(unittest.TestCase):
    def test_a_stalled_range_read_times_out(self):
        spec = importlib.util.spec_from_file_location('fetch_restore_scratch', SCRIPTS / 'fetch_restore_scratch.py')
        script = importlib.util.module_from_spec(spec)
        with mock.patch('urllib.request.urlopen', side_effect=Stalled) as urlopen, \
                self.assertRaises(Stalled):
            spec.loader.exec_module(script)
            script.Remote().read(22)
        self.assertIsNotNone(urlopen.call_args.kwargs.get('timeout'))

    def test_a_short_range_read_fails_under_python_optimize(self):
        # -O strips assert statements, so the check must not be one.
        code = f'''
import importlib.util, sys
from unittest import mock
sys.path.insert(0, {str(SCRIPTS)!r})
spec = importlib.util.spec_from_file_location('fetch_restore_scratch', {str(SCRIPTS / 'fetch_restore_scratch.py')!r})
script = importlib.util.module_from_spec(spec)
spec.loader.exec_module(script)
response = mock.MagicMock(status=206, headers={{'Content-Range': 'bytes 0-21/22'}})
response.__enter__.return_value = response
response.read.return_value = b'short'
with mock.patch('urllib.request.urlopen', return_value=response):
    script.Remote().read(22)
'''
        run = subprocess.run([sys.executable, '-O', '-c', code], capture_output=True, text=True)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn('short read', run.stderr)


class OutputPathTests(unittest.TestCase):
    def test_writes_under_the_repo_target_from_any_directory(self):
        member = 'checkpoints/detection/FT_Epoch_latest.pt'
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, 'w') as z:
            z.writestr(member, b'weights')
        real_zipfile = zipfile.ZipFile
        with tempfile.TemporaryDirectory() as repo, tempfile.TemporaryDirectory() as elsewhere:
            (Path(repo) / 'scripts').mkdir()
            copy = shutil.copy(SCRIPTS / 'fetch_restore_scratch.py', Path(repo) / 'scripts')
            spec = importlib.util.spec_from_file_location('fetch_restore_scratch_copy', copy)
            script = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(script)
            cwd = os.getcwd()
            os.chdir(elsewhere)
            try:
                with mock.patch('zipfile.ZipFile', lambda _: real_zipfile(archive)), \
                        contextlib.redirect_stdout(io.StringIO()):
                    script.main()
            finally:
                os.chdir(cwd)
            out = Path(repo) / 'target' / 'restore-export' / 'FT_Epoch_latest.pt'
            self.assertEqual(out.read_bytes(), b'weights')
            self.assertFalse((Path(elsewhere) / 'target').exists())


if __name__ == '__main__':
    unittest.main()
