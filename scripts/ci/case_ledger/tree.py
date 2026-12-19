"""Git trees read without a checkout."""
from __future__ import annotations

import atexit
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
        self._batch: Optional[subprocess.Popen[bytes]] = None
        atexit.register(self.close)
        res = _git(repo, 'ls-tree', '-r', '-z', self.sha)
        for entry in res.stdout.split('\0'):
            if not entry:
                continue
            meta, _, path = entry.partition('\t')
            parts = meta.split()
            if len(parts) >= 3 and parts[1] == 'blob':
                self._blobs[path] = parts[2]

    def close(self) -> None:
        proc = self._batch
        self._batch = None
        if proc is None:
            return
        try:
            if proc.stdin:
                proc.stdin.close()
        except OSError:
            pass
        try:
            if proc.stdout:
                proc.stdout.close()
        except OSError:
            pass
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
            proc.wait()

    def __del__(self) -> None:
        self.close()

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

    def _read_blob(self, blob: str) -> bytes:
        if self._batch is None or self._batch.poll() is not None:
            self._batch = subprocess.Popen(
                ['git', '-C', self.repo, 'cat-file', '--batch'],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
        assert self._batch.stdin is not None and self._batch.stdout is not None
        self._batch.stdin.write((blob + '\n').encode('ascii'))
        self._batch.stdin.flush()
        header = self._batch.stdout.readline().decode('ascii', errors='replace').strip().split()
        if len(header) < 3 or header[1] == 'missing':
            raise FileNotFoundError(f'blob {blob} missing in {self.repo}')
        size = int(header[2])
        data = self._batch.stdout.read(size)
        self._batch.stdout.read(1)
        return data

    def read(self, path: str) -> str:
        norm = os.path.normpath(path)
        if norm not in self._content_cache:
            blob = self._blobs.get(norm)
            if blob is None:
                raise FileNotFoundError(f'{norm} not in {self.sha}')
            self._content_cache[norm] = self._read_blob(blob).decode('utf-8', errors='replace')
        return self._content_cache[norm]
