"""Build the ONNX Runtime library Local Image ships, and put it beside the app.

    python3 scripts/ort_runtime.py [DIR ...]    (target/debug and target/release if none)

pyke (https://github.com/pykeio/ort) publishes ONNX Runtime 1.28.0 only as a static archive, with
Dawn beside it, built with the WebGPU execution provider (and Core ML on Apple silicon; the CPU's
alone on ARM64 Linux); Microsoft's own releases carry no WebGPU. This fetches the archive for the
host (pinned URL and SHA-256, through pinned_fetch.py), links one shared library out of it that
exports `OrtGetApiBase` alone, and copies it into each DIR with the libraries it loads: Dawn, and
on Windows the two DXC libraries Dawn loads by name and the Visual C++ runtime. It prints the name
of each file it put there, one per line, which `cargo xtask package` reads.

Ported from Greycard's crates/ort-dylib/src/main.rs (GPL-3.0-or-later, see docs/PORTS.md), whose
header gives the reasons for each link flag. Not `--whole-archive`: the archive holds some members
twice, so the link is rooted at `OrtGetApiBase` instead.

Needs a C++ toolchain: c++ (or $CXX) on Linux and macOS; on Windows a Visual Studio x64 developer
prompt (VCToolsInstallDir and VCToolsRedistDir set), with a toolset at least as new as the one the
archive was built with (14.51.36231). The Linux x86-64 archive needs glibc 2.38 or newer, to link
and to load. Downloads go to target/ort-runtime/; a second run with nothing changed fetches and
links nothing. Other hosts (an Intel Mac, Windows on ARM) have no archive: there the masking tools
are unavailable unless LOCAL_IMAGE_ORT_DYLIB names a library.
"""
import hashlib
import io
import lzma
import os
import platform
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

from pinned_fetch import fetch_pinned

ROOT = Path(__file__).resolve().parents[1]
CDN = 'https://cdn.pyke.io/0/pyke:ort-rs/ms@1.28.0'
# The dictionary ort-sys decodes pyke's archives with: they are a tar in a raw LZMA2 stream.
DICTIONARY = 1 << 26
# Dawn's floor; the library cannot load below it.
MACOS_FLOOR = '13.4'
# The Visual C++ runtime DLLs the x64 library and Dawn import (built /MD); the app itself links
# the C runtime statically.
VC_RUNTIME = ['msvcp140.dll', 'msvcp140_1.dll', 'msvcp140_atomic_wait.dll', 'vcruntime140.dll', 'vcruntime140_1.dll']

# (url, sha256, static archive, libraries beside it, library made), by (sys.platform, machine).
DISTS = {
    ('linux', 'x86_64'): (f'{CDN}/x86_64-unknown-linux-gnu+webgpu.tar.lzma2',
                          '68406bc32de516ee8baeaa4c5f2de2bb0031269f19ce8b76d64988c0498b93be',
                          'libonnxruntime.a', ['libwebgpu_dawn.so'], 'libonnxruntime.so'),
    ('linux', 'aarch64'): (f'{CDN}/aarch64-unknown-linux-gnu.tar.lzma2',
                           '06a050ab9137ccb32421d0cb49e9ccf72d9e18ab0aeb8f8d038d1b5cc844b35a',
                           'libonnxruntime.a', [], 'libonnxruntime.so'),
    ('darwin', 'arm64'): (f'{CDN}/aarch64-apple-darwin+coreml,webgpu.tar.lzma2',
                          'c887d7ec10b06832d95e0fa035a28425794b26e1a5c34804bda7c6b50f7197a3',
                          'libonnxruntime.a', ['libwebgpu_dawn.dylib'], 'libonnxruntime.dylib'),
    ('win32', 'AMD64'): (f'{CDN}/x86_64-pc-windows-msvc+webgpu.tar.lzma2',
                         '7e21d6e157b80e910ef6bc336846ed7958f13b9dbdd0b0369d6225a59aebd825',
                         'onnxruntime.lib', ['webgpu_dawn.dll', 'dxcompiler.dll', 'dxil.dll'], 'onnxruntime.dll'),
}

LINUX_EXPORTS = '{\n  global: OrtGetApiBase;\n  local: *;\n};\n'
WINDOWS_EXPORTS = 'LIBRARY onnxruntime\nEXPORTS\n    OrtGetApiBase\n'


class RawLzma2(io.RawIOBase):
    """The decompressed bytes of a raw LZMA2 stream (no .xz container)."""

    def __init__(self, f):
        self.f = f
        self.d = lzma.LZMADecompressor(lzma.FORMAT_RAW, filters=[{'id': lzma.FILTER_LZMA2, 'dict_size': DICTIONARY}])

    def readable(self):
        return True

    def readinto(self, b):
        while not self.d.eof:
            data = self.f.read(1 << 20) if self.d.needs_input else b''
            if self.d.needs_input and not data:
                raise ValueError('the archive ends inside its LZMA2 stream')
            out = self.d.decompress(data, max_length=len(b))
            if out:
                b[:len(out)] = out
                return len(out)
        return 0


def unpack(archive, src, wanted):
    """The top-level files named in `wanted`, written to `src`; anything else in the tar is skipped."""
    src.mkdir(parents=True)
    with archive.open('rb') as f, tarfile.open(fileobj=io.BufferedReader(RawLzma2(f), 1 << 20), mode='r|') as tar:
        for member in tar:
            name = member.name.removeprefix('./')
            if member.isfile() and name in wanted:
                with tar.extractfile(member) as data, (src / name).open('wb') as out:
                    shutil.copyfileobj(data, out)
    missing = [w for w in wanted if not (src / w).is_file()]
    if missing:
        raise RuntimeError(f'{archive} has no {", ".join(missing)}')


def linux_args(archive, src, library, exports, dawn):
    args = ['-shared', '-o', str(library), '-Wl,-soname,libonnxruntime.so', '-Wl,-u,OrtGetApiBase', str(archive), f'-L{src}',
            f'-Wl,--version-script={exports}']
    if dawn:
        args += ['-lwebgpu_dawn', '-Wl,-rpath,$ORIGIN']
    # noexecstack: an object in the archive has no stack note, and glibc 2.41 on refuses to load a
    # library an older ld then marks with an executable stack.
    return args + ['-Wl,-z,defs', '-Wl,-z,noexecstack', '-Wl,--gc-sections', '-Wl,--as-needed', '-s', '-lstdc++', '-lm', '-ldl', '-lpthread']


def macos_args(archive, src, library):
    return ['-dynamiclib', '-o', str(library), '-install_name', '@rpath/libonnxruntime.dylib', '-Wl,-u,_OrtGetApiBase',
            '-Wl,-exported_symbol,_OrtGetApiBase', f'-mmacosx-version-min={MACOS_FLOOR}', str(archive), f'-L{src}', '-lwebgpu_dawn',
            '-Wl,-rpath,@loader_path', '-Wl,-dead_strip', '-Wl,-S', '-Wl,-x', '-framework', 'Foundation', '-framework', 'CoreFoundation',
            '-framework', 'CoreML', '-lobjc', '-lc++']


def windows_args(archive, src, library, exports, work):
    return ['/NOLOGO', '/DLL', '/MACHINE:X64', f'/OUT:{library}', f'/IMPLIB:{work / "onnxruntime.imp.lib"}', f'/DEF:{exports}',
            '/INCLUDE:OrtGetApiBase', '/OPT:REF', '/OPT:ICF', '/INCREMENTAL:NO', '/DEBUG:NONE', '/Brepro', str(archive),
            str(src / 'webgpu_dawn.lib'), 'kernel32.lib', 'advapi32.lib', 'setupapi.lib', 'dxgi.lib', 'dbghelp.lib', 'pathcch.lib']


def vs_dir(name):
    value = os.environ.get(name)
    if not value:
        raise RuntimeError(f'{name} is not set: run this from a Visual Studio x64 developer prompt')
    return Path(value)


def recipe(host, archive, beside, src, library, work):
    """(program, arguments, exports file, its text) for linking `library`."""
    if host == 'linux':
        exports = work / 'exports.map'
        return os.environ.get('CXX') or 'c++', linux_args(archive, src, library, exports, 'libwebgpu_dawn.so' in beside), exports, LINUX_EXPORTS
    if host == 'darwin':
        return os.environ.get('CXX') or 'c++', macos_args(archive, src, library), None, ''
    exports = work / 'onnxruntime.def'
    link = vs_dir('VCToolsInstallDir') / 'bin' / 'Hostx64' / 'x64' / 'link.exe'
    return str(link), windows_args(archive, src, library, exports, work), exports, WINDOWS_EXPORTS


def make(host, dist, work):
    """The directory holding the library and the libraries beside it, linked unless a run with the
    same archive and recipe already made them."""
    url, sha256, archive_name, beside, library = dist
    src, out = work / 'src', work / 'lib'
    program, args, exports, text = recipe(host, src / archive_name, beside, src, out / library, work)
    stamp = hashlib.sha256('\0'.join([sha256, program, *args, text]).encode()).hexdigest()
    files = [library, *beside]
    if (out / '.made').is_file() and (out / '.made').read_text() == stamp and all((out / f).is_file() for f in files):
        return out
    if not (src / '.unpacked').is_file() or (src / '.unpacked').read_text() != sha256:
        archive = work / 'archive.tar.lzma2'
        fetch_pinned(url, archive, sha256)
        shutil.rmtree(src, ignore_errors=True)
        print(f'unpacking into {src}', file=sys.stderr)
        unpack(archive, src, [archive_name, *beside])
        (src / '.unpacked').write_text(sha256)
        archive.unlink()
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    if exports:
        exports.write_text(text)
    print(f'linking {out / library}', file=sys.stderr)
    subprocess.run([program, *args], check=True, stdout=sys.stderr)
    for f in beside:
        shutil.copyfile(src / f, out / f)
    (out / '.made').write_text(stamp)
    return out


def vc_runtime():
    """The x64 Visual C++ runtime DLLs from the toolset's own redistributable folder."""
    crts = sorted((vs_dir('VCToolsRedistDir') / 'x64').glob('Microsoft.VC*.CRT'))
    if not crts:
        raise RuntimeError('no x64 Microsoft.VC*.CRT folder under VCToolsRedistDir')
    return [crts[-1] / dll for dll in VC_RUNTIME]


def main(argv):
    host, machine = sys.platform, platform.machine()
    dist = DISTS.get((host, machine))
    if dist is None:
        raise SystemExit(f'no ONNX Runtime archive for {host} {machine}; '
                         'the masking tools need a library named by LOCAL_IMAGE_ORT_DYLIB there')
    target = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'target')
    made = make(host, dist, target / 'ort-runtime' / dist[1][:16])
    files = [made / dist[4], *(made / f for f in dist[3])] + (vc_runtime() if host == 'win32' else [])
    for d in [Path(a) for a in argv] or [target / 'debug', target / 'release']:
        d.mkdir(parents=True, exist_ok=True)
        for f in files:
            shutil.copyfile(f, d / f.name)
    for f in files:
        print(f.name)


if __name__ == '__main__':
    main(sys.argv[1:])
