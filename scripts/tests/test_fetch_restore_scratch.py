"""fetch_restore_scratch.py range reads, exercised with a stubbed urlopen and no downloads."""
import importlib.util
from pathlib import Path
import sys
import unittest
from unittest import mock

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


if __name__ == '__main__':
    unittest.main()
