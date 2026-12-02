"""demosaic_refvec.py run from outside the repository root, without network or a compiler."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'demosaic_refvec.py'


class DemosaicRefvecTests(unittest.TestCase):
    def test_wrong_source_fails_under_optimise_and_writes_nothing_in_cwd(self):
        with tempfile.TemporaryDirectory() as tmp:
            cwd = Path(tmp) / 'cwd'
            cwd.mkdir()
            header = Path(tmp) / 'sources/dt/src/common/darktable.h'
            header.parent.mkdir(parents=True)
            header.write_text('#define DT_LMMSE_TILESIZE 1\n')
            run = subprocess.run([sys.executable, '-O', str(SCRIPT), '--sources', str(Path(tmp) / 'sources')],
                                 cwd=cwd, capture_output=True, text=True, timeout=60)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('SHA-256 mismatch', run.stderr)
            self.assertEqual(list(cwd.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
