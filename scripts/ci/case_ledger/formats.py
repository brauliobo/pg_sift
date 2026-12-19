"""The Format 1 plan: which tests format1-skip.txt keeps out of it."""
from __future__ import annotations

from typing import List

from case_ledger.tree import TreeSnapshot


def _read_format1_skips(tree: TreeSnapshot) -> List[str]:
    if not tree.exists('scripts/ci/format1-skip.txt'):
        return []
    pats: List[str] = []
    for line in tree.read('scripts/ci/format1-skip.txt').splitlines():
        s = line.split('#', 1)[0].strip()
        if s:
            pats.extend(s.split())
    return pats


def _is_f1_skipped(stem: str, patterns: List[str]) -> bool:
    job = f'installcheck-{stem}'
    for pat in patterns:
        if pat.endswith('*'):
            if job.startswith(pat[:-1]):
                return True
        elif job == pat:
            return True
    return False
