"""The affected cases of a tree: tests, their expected variants and the manifests that select them."""
from __future__ import annotations

import os
import re
from typing import Dict, List, Optional, Set, Tuple

from case_ledger.formats import _is_f1_skipped, _read_format1_skips, pins_format
from case_ledger.parse import expand_sql_file, extract_isolation_assertions, extract_tap_assertions, split_sql_statements
from case_ledger.tree import TreeSnapshot, _sha256_text


def _read_smoke_set(tree: TreeSnapshot) -> Set[str]:
    if not tree.exists('scripts/ci/smoke.txt'):
        return set()
    return {
        line.strip()
        for line in tree.read('scripts/ci/smoke.txt').splitlines()
        if line.strip() and not line.strip().startswith('#')
    }


def _expected_variants(tree: TreeSnapshot, stem: str, out_prefix: str = 'test/expected') -> List[str]:
    variants: List[str] = []
    base_out = f'{out_prefix}/{stem}.out'
    if tree.exists(base_out):
        variants.append('default')
    for idx in range(1, 20):
        alt = f'{out_prefix}/{stem}_{idx}.out'
        if tree.exists(alt):
            variants.append(f'_{idx}')
    return variants


def collect_tree_cases(
    tree: TreeSnapshot,
    changed_paths: Set[str],
    dynamic_callers: Optional[Dict[str, List[str]]] = None,
) -> Tuple[Dict[str, Dict[str, object]], List[str]]:
    """Close over helpers, expected outputs, and manifests to find all affected cases."""
    errors: List[str] = []
    cases: Dict[str, Dict[str, object]] = {}
    f1_skips = _read_format1_skips(tree)
    smoke_set = _read_smoke_set(tree)

    # 1. SQL tests + reverse closure over \i / \ir includes and expected outputs
    sql_files = tree.files_under('test/sql', '.sql')
    changed_sql_helpers = {p for p in changed_paths if p.startswith('test/common/sql/')}
    changed_expected_stems: Set[str] = set()
    for p in changed_paths:
        if p.startswith('test/expected/') and p.endswith('.out'):
            stem = p[len('test/expected/'):-4]
            changed_expected_stems.add(stem)
            m = re.fullmatch(r'(.*)_\d+', stem)
            if m and tree.exists(f'test/sql/{m.group(1)}.sql'):
                changed_expected_stems.add(m.group(1))

    for rel in sql_files:
        stem = rel[len('test/sql/'):-4]
        direct = (rel in changed_paths) or (stem in changed_expected_stems)
        # Only expand every SQL file if helpers changed or it is directly changed
        if not direct and not changed_sql_helpers:
            continue
        expanded, includes, inc_errs = expand_sql_file(tree, rel, dynamic_callers)
        affected_via_helper = bool(changed_sql_helpers.intersection(includes))
        if not direct and not affected_via_helper:
            continue
        errors.extend(inc_errs)
        case_id = f'sql:{stem}'
        ambient_formats = ['f2'] if _is_f1_skipped(stem, f1_skips) else ['f2', 'f1']
        exp_variants = _expected_variants(tree, stem)
        exp_blobs = {}
        for v in exp_variants:
            ep = f'test/expected/{stem}.out' if v == 'default' else f'test/expected/{stem}{v}.out'
            if tree.exists(ep):
                exp_blobs[v] = tree.blob_sha(ep)
        stmts = split_sql_statements(expanded)
        cases[case_id] = {
            'case_id': case_id,
            'driver': 'sql',
            'stem': stem,
            'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
            'path': rel,
            'blob_sha': tree.blob_sha(rel),
            'includes': {inc: tree.blob_sha(inc) for inc in includes},
            'expanded_sha256': _sha256_text(expanded),
            'ambient_formats': ambient_formats,
            'expected_variants': exp_variants,
            'expected_blobs': exp_blobs,
            'in_smoke': stem in smoke_set,
            'format_pinned': pins_format(expanded),
            'assertions': stmts,
        }

    # 2. TAP scripts + reverse closure over test/t/lib/
    changed_tap_libs = {p for p in changed_paths if p.startswith('test/t/lib/')}
    for ext in ('.sh', '.pl'):
        for rel in tree.files_under('test/t', ext):
            if rel.startswith('test/t/lib/'):
                continue
            direct = rel in changed_paths
            if not direct and not changed_tap_libs:
                continue
            text = tree.read(rel)
            via_lib = any(os.path.basename(lib) in text for lib in changed_tap_libs)
            if not direct and not via_lib:
                continue
            stem = rel[len('test/t/'):-len(ext)]
            case_id = f'tap:{stem}'
            cases[case_id] = {
                'case_id': case_id,
                'driver': 'tap',
                'stem': stem,
                'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
                'path': rel,
                'blob_sha': tree.blob_sha(rel),
                'includes': {},
                'expanded_sha256': _sha256_text(text),
                'ambient_formats': ['f2'],
                'expected_variants': ['tap'],
                'expected_blobs': {},
                'in_smoke': False,
                'assertions': extract_tap_assertions(text),
            }

    # 3. Isolation specs
    changed_iso_stems: Set[str] = set()
    for p in changed_paths:
        if p.startswith('test/isolation/expected/') and p.endswith('.out'):
            stem = p[len('test/isolation/expected/'):-4]
            changed_iso_stems.add(stem)
            m = re.fullmatch(r'(.*)_\d+', stem)
            if m and tree.exists(f'test/isolation/specs/{m.group(1)}.spec'):
                changed_iso_stems.add(m.group(1))
    for rel in tree.files_under('test/isolation/specs', '.spec'):
        stem = rel[len('test/isolation/specs/'):-5]
        if rel not in changed_paths and stem not in changed_iso_stems:
            continue
        text = tree.read(rel)
        case_id = f'isolation:{stem}'
        cases[case_id] = {
            'case_id': case_id,
            'driver': 'isolation',
            'stem': stem,
            'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
            'path': rel,
            'blob_sha': tree.blob_sha(rel),
            'includes': {},
            'expanded_sha256': _sha256_text(text),
            'ambient_formats': ['f2'],
            'expected_variants': _expected_variants(tree, stem, 'test/isolation/expected'),
            'expected_blobs': {},
            'in_smoke': False,
            'assertions': extract_isolation_assertions(text),
        }

    return cases, errors
