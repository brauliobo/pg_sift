"""Git trees read without a checkout."""
from __future__ import annotations

import hashlib
import os
import subprocess
from typing import Dict, List, Optional


def _git(repo: str, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ['git', '-C', repo, *args],
        capture_output=True,
        text=True,
        check=check,
    )


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


class TreeSnapshot:
    """Read-only view of a git commit/tree without checking it out."""

    def __init__(self, repo: str, rev: str):
        self.repo = repo
        self.rev = rev
        self.sha = _git(repo, 'rev-parse', '--verify', f'{rev}^{{commit}}').stdout.strip()
        self._blobs: Dict[str, str] = {}
        self._content_cache: Dict[str, str] = {}
        res = _git(repo, 'ls-tree', '-r', '-z', self.sha)
        for entry in res.stdout.split('\0'):
            if not entry:
                continue
            meta, _, path = entry.partition('\t')
            parts = meta.split()
            if len(parts) >= 3 and parts[1] == 'blob':
                self._blobs[path] = parts[2]

    def exists(self, path: str) -> bool:
        return os.path.normpath(path) in self._blobs

    def blob_sha(self, path: str) -> Optional[str]:
        return self._blobs.get(os.path.normpath(path))

    def files_under(self, prefix: str, suffix: str = '') -> List[str]:
        pref = prefix.rstrip('/') + '/'
        return sorted(
            p for p in self._blobs
            if p.startswith(pref) and (not suffix or p.endswith(suffix))
        )

    def read(self, path: str) -> str:
        norm = os.path.normpath(path)
        if norm not in self._content_cache:
            blob = self._blobs.get(norm)
            if blob is None:
                raise FileNotFoundError(f'{norm} not in {self.sha}')
            res = subprocess.run(
                ['git', '-C', self.repo, 'cat-file', 'blob', blob],
                capture_output=True,
                check=True,
            )
            self._content_cache[norm] = res.stdout.decode('utf-8', errors='replace')
        return self._content_cache[norm]
