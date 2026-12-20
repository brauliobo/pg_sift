"""Shared reader for fragmented registration files (<file>.d/*)."""

from pathlib import Path


def fragment_paths(path):
    """Return sorted fragment files in PATH.d/ if that dir exists, else [PATH] if it exists."""
    p = Path(path)
    d = p.with_name(p.name + '.d')
    if d.is_dir():
        return sorted((f for f in d.iterdir() if f.is_file()), key=lambda f: f.name)
    if p.is_file():
        return [p]
    return []


def read_fragments(path, encoding='utf-8'):
    """Concatenate fragment files for PATH in sorted filename order."""
    return ''.join(f.read_text(encoding=encoding) for f in fragment_paths(path))
