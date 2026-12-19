#!/usr/bin/env python3
"""Build a self-contained Rust crate archive from the pinned vendor sources.

Run with .venv/bin/python tools/package_native.py. Generated vendor copies
are ignored; Cargo's explicit include list puts them in the archive.
"""
from pathlib import Path
import shutil
import subprocess

REPO = Path(__file__).resolve().parents[1]
CRATE = REPO / 'crates' / 'slick-patch'


def main():
    destination = CRATE / 'native' / 'vendor'
    if destination.exists():
        shutil.rmtree(destination)
    for tree in ['hdiff', 'zstd']:
        source = REPO / 'third_party' / tree
        for path in source.rglob('*'):
            if path.is_file() and path.suffix in {'.h', '.c', '.cpp'}:
                target = destination / tree / path.relative_to(source)
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, target)
    for name in ['LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES']:
        shutil.copy2(REPO / name, destination / name)
    subprocess.run(['cargo', 'package', '--allow-dirty', '--manifest-path', str(CRATE / 'Cargo.toml')], cwd=REPO, check=True)
    import re
    version = re.search(r'^version = "([^"]+)"', (REPO / 'Cargo.toml').read_text(), re.MULTILINE).group(1)
    archive = REPO / 'target' / 'package' / f'slick-patch-{version}.crate'
    (REPO / 'dist').mkdir(exist_ok=True)
    shutil.copy2(archive, REPO / 'dist' / archive.name)
    print(REPO / 'dist' / archive.name)


if __name__ == '__main__':
    main()
