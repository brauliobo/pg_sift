"""Accepted-drops ledger helpers for coverage-equivalence.py."""

import re
import subprocess
from typing import Any, Dict, List, Optional, Set, Tuple


def _load_accepted_ledger(path: str) -> List[Dict[str, str]]:
    """Load tab-separated accepted-drops ledger (format, old_test, item, commit, reason)."""
    rows: List[Dict[str, str]] = []
    with open(path, 'r', encoding='utf-8') as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip('\n')
            if not line.strip() or line.lstrip().startswith('#'):
                continue
            parts = line.split('\t')
            if len(parts) != 5:
                raise ValueError(f'{path}:{lineno}: expected 5 tab-separated columns, got {len(parts)}')
            fmt, old_test, item, commit, reason = (p.strip() for p in parts)
            if fmt not in ('f1', 'f2'):
                raise ValueError(f'{path}:{lineno}: invalid format {fmt!r} (expected f1 or f2)')
            if not old_test or not item or not commit or not reason:
                raise ValueError(f'{path}:{lineno}: empty required column')
            rows.append({
                'line': lineno,
                'format': fmt,
                'old_test': old_test,
                'item': item,
                'commit': commit,
                'reason': reason,
            })
    return rows


def _parse_ledger_item(item: str) -> Tuple[str, Optional[Tuple[int, int]], Optional[str]]:
    """Parse 'file:line', 'file:start-end', or 'file:func'."""
    if ':' not in item:
        raise ValueError(f'invalid ledger item {item!r}: expected file:line[-end] or file:func')
    src, spec = item.rsplit(':', 1)
    m_range = re.match(r'^(\d+)-(\d+)$', spec)
    if m_range:
        lo, hi = int(m_range.group(1)), int(m_range.group(2))
        if lo > hi:
            raise ValueError(f'invalid ledger line range {item!r}: {lo} > {hi}')
        return src, (lo, hi), None
    m_line = re.match(r'^(\d+)$', spec)
    if m_line:
        ln = int(m_line.group(1))
        return src, (ln, ln), None
    return src, None, spec


def _match_ledger_item(
    item: str,
    rep_funcs: Set[Tuple[Any, ...]],
    rep_lines: Set[Tuple[Any, ...]],
    rep_edges: Set[Tuple[Any, ...]],
) -> Tuple[Set[Tuple[Any, ...]], Set[Tuple[Any, ...]], Set[Tuple[Any, ...]]]:
    """Return subsets of repeatable missing (funcs, lines, edges) matched by item."""
    src, line_range, func_name = _parse_ledger_item(item)
    if line_range is not None:
        lo, hi = line_range
        mf: Set[Tuple[Any, ...]] = set()
        ml = {x for x in rep_lines if x[0] == src and lo <= int(x[1]) <= hi}
        me = {x for x in rep_edges if x[1] == src and lo <= int(x[3]) <= hi}
        return mf, ml, me
    mf = {x for x in rep_funcs if x[0] == src and x[1] == func_name}
    ml = set()
    me = {x for x in rep_edges if x[1] == src and x[2] == func_name}
    return mf, ml, me


def _commit_status(repo: str, base: str, commit: str) -> Tuple[str, str]:
    """Return (status, reason): 'in_range', 'pre_base', or 'out_of_range'."""
    def _is_ancestor(anc: str, desc: str) -> bool:
        return subprocess.run(
            ['git', '-C', repo, 'merge-base', '--is-ancestor', anc, desc],
            capture_output=True,
            text=True,
            check=False,
        ).returncode == 0

    if not _is_ancestor(commit, 'HEAD'):
        return 'out_of_range', f'commit {commit} is not an ancestor of HEAD'
    if _is_ancestor(commit, base):
        return 'pre_base', ''
    if not _is_ancestor(base, commit):
        return 'out_of_range', f'commit {commit} is not a descendant of base {base}'
    return 'in_range', ''
