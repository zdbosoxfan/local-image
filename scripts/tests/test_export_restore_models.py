"""DDColor export guard, run with fake torch and onnx modules so no weights are needed."""
import contextlib
import io
import pathlib
import sys
import tempfile
import types
import unittest
from unittest import mock

SCRIPT = pathlib.Path(__file__).parents[1] / 'export_restore_models.py'


class Value:
    def __init__(self, v):
        self.v = v

    def __sub__(self, other):
        return Value(self.v - other.v)

    def abs(self):
        return Value(abs(self.v))

    def max(self):
        return self

    def item(self):
        return self.v

    def reshape(self, *shape):
        return self


class SpectralModel:
    """Its outputs change once spectral norm is removed, as a broken freeze would."""
    weight_orig = 1
    frozen = False

    def __init__(self, **config):
        pass

    def load_state_dict(self, state, strict):
        pass

    def eval(self):
        pass

    def modules(self):
        return [self]

    def __call__(self, x):
        return Value(0.1 if self.frozen else 0.0)


def fake_module(name, attrs):
    m = types.ModuleType(name)
    m.__dict__.update(attrs)
    return m


class DDColorExportTests(unittest.TestCase):
    def test_ddcolor_export_refuses_changed_outputs_under_optimised_python(self):
        export = mock.Mock(side_effect=lambda model, x, path, **kw: pathlib.Path(path).write_bytes(b''))
        torch = fake_module('torch', dict(
            set_num_threads=lambda n: None, manual_seed=lambda s: None,
            load=lambda *a, **kw: {'params': {'encoder.arch.head_cls.weight': 0,
                                              'encoder.arch.head_cls.bias': 0}},
            linspace=lambda *a: Value(0.0), no_grad=contextlib.nullcontext,
            nn=types.SimpleNamespace(utils=types.SimpleNamespace(
                remove_spectral_norm=lambda m: setattr(m, 'frozen', True))),
            onnx=types.SimpleNamespace(export=export)))
        onnx = fake_module('onnx', dict(load=lambda p: None,
                                        checker=types.SimpleNamespace(check_model=lambda m: None)))
        fakes = {'torch': torch, 'onnx': onnx, 'basicsr': fake_module('basicsr', {}),
                 'basicsr.archs': fake_module('basicsr.archs', {}),
                 'basicsr.archs.ddcolor_arch': fake_module('basicsr.archs.ddcolor_arch',
                                                           dict(DDColor=SpectralModel))}
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.dict(sys.modules, fakes), \
                mock.patch.object(sys, 'path', list(sys.path)), \
                contextlib.redirect_stdout(io.StringIO()):
            ns = {'__name__': 'export_restore_models'}
            # optimize=2 compiles the script as `python -O` would.
            exec(compile(SCRIPT.read_text(), str(SCRIPT), 'exec', optimize=2), ns)
            ns['verified'] = lambda path, expected: None
            argv = ['export_restore_models.py', 'ddcolor', '--source', tmp,
                    '--checkpoint', f'{tmp}/ddcolor.pth', '--output', f'{tmp}/ddcolor.onnx']
            with mock.patch.object(sys, 'argv', argv), self.assertRaises(ValueError):
                ns['main']()
        export.assert_not_called()


if __name__ == '__main__':
    unittest.main()
