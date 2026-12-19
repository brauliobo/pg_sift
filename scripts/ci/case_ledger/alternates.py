"""Alternate expected outputs retired with scripts/check/alternates.sh --removed."""
from __future__ import annotations

from typing import Dict, Set

from case_ledger.tree import TreeSnapshot

EXPECTED_DIRS = {'sql': 'test/expected', 'isolation': 'test/isolation/expected'}


def _read_removed_alternates(tree: TreeSnapshot) -> Set[str]:
    if not tree.exists('scripts/check/alternates.allow'):
        return set()
    rows = (line.split('\t') for line in tree.read('scripts/check/alternates.allow').splitlines())
    return {cols[1] for cols in rows if cols[0] == 'removed' and len(cols) > 1}


def _carried_alternate(old: Dict[str, object], new: Dict[str, object], ev: str, removed: Set[str]) -> str:
    """An alternate retired with scripts/check/alternates.sh --removed is carried by a sibling with the same bytes,
    else by the main output it was probed to pass on every major."""
    if ev == 'default' or f"{EXPECTED_DIRS.get(str(old['driver']))}/{old['stem']}{ev}.out" not in removed:
        return ev
    blob = old['expected_blobs'][ev]
    return ([v for v, b in new['expected_blobs'].items() if b == blob] or ['default'])[0]
