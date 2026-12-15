"""The ONNX Runtime build step, on synthetic archives: nothing is fetched or linked."""
import io
import lzma
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).parents[1]))
import ort_runtime  # noqa: E402


def archive(entries):
    """A tar of `(name, bytes or None for a directory)` in a raw LZMA2 stream, as pyke ships it."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode='w') as tar:
        for name, data in entries:
            info = tarfile.TarInfo(name)
            if data is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            else:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    filters = [{'id': lzma.FILTER_LZMA2, 'dict_size': ort_runtime.DICTIONARY}]
    return lzma.compress(raw.getvalue(), format=lzma.FORMAT_RAW, filters=filters)


class OrtRuntimeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)

    def test_unpack_keeps_the_wanted_files_and_nothing_else(self):
        path = self.dir / 'a.tar.lzma2'
        path.write_bytes(archive([('lib', None), ('./libonnxruntime.a', b'\x07' * 70000), ('../escape', b'x'),
                                  ('include/onnxruntime_c_api.h', b'h'), ('libwebgpu_dawn.so', b'dawn')]))
        ort_runtime.unpack(path, self.dir / 'src', ['libonnxruntime.a', 'libwebgpu_dawn.so'])
        self.assertEqual(sorted(p.name for p in (self.dir / 'src').iterdir()), ['libonnxruntime.a', 'libwebgpu_dawn.so'])
        self.assertEqual((self.dir / 'src/libonnxruntime.a').read_bytes(), b'\x07' * 70000)
        self.assertFalse((self.dir / 'escape').exists())

    def test_unpack_names_a_missing_file_and_a_cut_stream(self):
        path = self.dir / 'a.tar.lzma2'
        path.write_bytes(archive([('libonnxruntime.a', b'a')]))
        with self.assertRaisesRegex(RuntimeError, 'libwebgpu_dawn.so'):
            ort_runtime.unpack(path, self.dir / 'one', ['libonnxruntime.a', 'libwebgpu_dawn.so'])
        path.write_bytes(path.read_bytes()[:40])
        with self.assertRaises((ValueError, tarfile.TarError)):
            ort_runtime.unpack(path, self.dir / 'two', ['libonnxruntime.a'])

    def test_every_link_exports_the_api_base_alone_and_never_the_whole_archive(self):
        a, s, l, x, w = Path('/s/a'), Path('/s'), Path('/o/l'), Path('/w/x'), Path('/w')
        linux = ort_runtime.linux_args(a, s, l, x, True)
        self.assertIn('-Wl,--version-script=/w/x', linux)
        self.assertEqual(linux[linux.index('-lwebgpu_dawn') + 1], '-Wl,-rpath,$ORIGIN')
        cpu = ort_runtime.linux_args(a, s, l, x, False)
        self.assertFalse([arg for arg in cpu if 'dawn' in arg or 'rpath' in arg])
        mac = ort_runtime.macos_args(a, s, l)
        self.assertIn('-Wl,-exported_symbol,_OrtGetApiBase', mac)
        self.assertIn('-Wl,-rpath,@loader_path', mac)
        win = ort_runtime.windows_args(a, s, l, x, w)
        self.assertIn('/INCLUDE:OrtGetApiBase', win)
        for args in (linux, mac, win):
            self.assertFalse([arg for arg in args if 'whole-archive' in arg or 'WHOLEARCHIVE' in arg or 'force_load' in arg])

    def test_every_archive_is_pinned(self):
        for url, sha256, *_ in ort_runtime.DISTS.values():
            self.assertTrue(url.startswith('https://cdn.pyke.io/0/pyke:ort-rs/ms@1.28.0/'), url)
            self.assertRegex(sha256, '^[0-9a-f]{64}$')


if __name__ == '__main__':
    unittest.main()
