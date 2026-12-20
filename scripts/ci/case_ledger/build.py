"""Mapping every affected old assertion to a running successor."""
from __future__ import annotations

import collections
import difflib
from typing import Dict, List, Optional, Set, Tuple

from case_ledger.alternates import _carried_alternate, _read_removed_alternates
from case_ledger.core import _read_smoke_set, collect_tree_cases
from case_ledger.formats import _carried_format, _is_f1_skipped, _read_format1_skips
from case_ledger.tree import TreeSnapshot, _git
from case_ledger.validate import OBLIGATION_FIELDS, validate_ledger


def _carried_variant(old: Dict[str, object], new: Dict[str, object], variant: str, removed: Set[str]) -> str:
    fmt, ev = variant.split(':', 1)
    return f'{_carried_format(new, fmt)}:{_carried_alternate(old, new, ev, removed)}'


def _map_ordinals(
    old_stmts: List[Dict[str, object]],
    new_stmts: List[Dict[str, object]],
) -> Tuple[Dict[int, int], Set[int]]:
    """Align old and new statement lists by content hash so shifted ordinals stay mapped."""
    old_hashes = [str(s.get('sha256', '')) for s in old_stmts]
    new_hashes = [str(s.get('sha256', '')) for s in new_stmts]
    ordinal_map: Dict[int, int] = {}
    dropped_session: Set[int] = set()
    sm = difflib.SequenceMatcher(None, old_hashes, new_hashes, autojunk=False)
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag == 'equal':
            for k in range(i2 - i1):
                ordinal_map[int(old_stmts[i1 + k]['ordinal'])] = int(new_stmts[j1 + k]['ordinal'])
        elif tag == 'replace':
            paired = min(i2 - i1, j2 - j1)
            for k in range(paired):
                ordinal_map[int(old_stmts[i1 + k]['ordinal'])] = int(new_stmts[j1 + k]['ordinal'])
            for k in range(paired, i2 - i1):
                if old_stmts[i1 + k].get('kind') == 'session':
                    dropped_session.add(int(old_stmts[i1 + k]['ordinal']))
        elif tag == 'delete':
            for i in range(i1, i2):
                if old_stmts[i].get('kind') == 'session':
                    dropped_session.add(int(old_stmts[i]['ordinal']))
    return ordinal_map, dropped_session


def _default_obligations(case_obj: Dict[str, object], stmt: Dict[str, object], variant: str) -> Dict[str, str]:
    return {
        'setup': str(case_obj.get('driver', 'sql')),
        'data': str(stmt.get('sha256', ''))[:16],
        'repetition': '1',
        'state': 'clean_db',
        'session': 'single',
        'variant': variant,
        'oracle': str(stmt.get('kind', 'query')),
        'trigger': 'smoke' if case_obj.get('in_smoke') else 'standard',
        'defect_sensitivity': str(stmt.get('kind', 'query')),
    }


def build_ledger(
    repo: str,
    base_ref: str,
    head_ref: str,
    explicit_mappings: Optional[List[Dict[str, object]]] = None,
    dynamic_callers: Optional[Dict[str, List[str]]] = None,
) -> Dict[str, object]:
    """Build a blob-bound ledger between base_ref and head_ref with rename detection off."""
    base_tree = TreeSnapshot(repo, base_ref)
    head_tree = TreeSnapshot(repo, head_ref)

    diff_res = _git(repo, 'diff', '--no-renames', '--name-status', base_tree.sha, head_tree.sha)
    changed_paths: Set[str] = set()
    diff_entries: List[Dict[str, str]] = []
    for line in diff_res.stdout.splitlines():
        if not line.strip():
            continue
        parts = line.split('\t')
        status, path = parts[0], parts[1]
        changed_paths.add(path)
        diff_entries.append({'status': status, 'path': path})

    # Manifest changes (format1-skip.txt, smoke.txt) affect every test whose status flipped.
    if 'scripts/ci/format1-skip.txt' in changed_paths or any(p.startswith('scripts/ci/format1-skip.txt.d/') for p in changed_paths):
        old_skips = _read_format1_skips(base_tree)
        new_skips = _read_format1_skips(head_tree)
        all_sql = set(base_tree.files_under('test/sql', '.sql')) | set(head_tree.files_under('test/sql', '.sql'))
        for rel in all_sql:
            stem = rel[len('test/sql/'):-4]
            if _is_f1_skipped(stem, old_skips) != _is_f1_skipped(stem, new_skips):
                changed_paths.add(rel)
    if 'scripts/ci/smoke.txt' in changed_paths:
        flipped = _read_smoke_set(base_tree) ^ _read_smoke_set(head_tree)
        for stem in flipped:
            changed_paths.add(f'test/sql/{stem}.sql')

    old_cases, old_errs = collect_tree_cases(base_tree, changed_paths, dynamic_callers)
    new_cases, new_errs = collect_tree_cases(head_tree, changed_paths, dynamic_callers)

    removed_alternates = _read_removed_alternates(head_tree)

    errors: List[str] = []
    errors.extend(f'base: {e}' for e in old_errs)
    errors.extend(f'head: {e}' for e in new_errs)

    rows: List[Dict[str, object]] = []
    exact_moves: List[Dict[str, str]] = []
    explicit_by_old: Dict[Tuple[str, int, str], List[Dict[str, object]]] = collections.defaultdict(list)
    explicit_case_map: Dict[str, str] = {}

    if explicit_mappings:
        for idx, item in enumerate(explicit_mappings, 1):
            oc = str(item.get('old_case', '')).strip()
            nc = str(item.get('new_case', '')).strip()
            if not oc or not nc:
                errors.append(f'mapping[{idx}]: missing old_case or new_case')
                continue
            if 'old_ordinal' in item:
                ov = str(item.get('variant', 'f2:default'))
                explicit_by_old[(oc, int(item['old_ordinal']), ov)].append(item)
            else:
                if oc in explicit_case_map and explicit_case_map[oc] != nc:
                    errors.append(f'mapping[{idx}]: ambiguous case mapping for {oc}: {explicit_case_map[oc]} vs {nc}')
                explicit_case_map[oc] = nc

    # Index head cases by expanded_sha256 for exact byte-move detection
    head_by_expanded: Dict[str, List[str]] = collections.defaultdict(list)
    for cid, cobj in new_cases.items():
        head_by_expanded[str(cobj['expanded_sha256'])].append(cid)

    # Check for typos in explicit_mappings (old_case / new_case not found)
    if explicit_mappings:
        for idx, item in enumerate(explicit_mappings, 1):
            oc = str(item.get('old_case', '')).strip()
            nc = str(item.get('new_case', '')).strip()
            if oc and oc not in old_cases:
                errors.append(f'mapping[{idx}]: old_case "{oc}" does not exist in base affected cases (typo or stale)')
            if nc and nc not in new_cases:
                errors.append(f'mapping[{idx}]: new_case "{nc}" does not exist in head affected cases (typo or missing)')

    for old_cid in sorted(old_cases):
        oc = old_cases[old_cid]
        old_variants = [
            f'{fmt}:{ev}'
            for fmt in oc['ambient_formats']
            for ev in (oc['expected_variants'] or ['default'])
        ]
        # Determine default target case if any
        target_cid: Optional[str] = None
        mapping_kind = 'identity'
        if old_cid in explicit_case_map:
            target_cid = explicit_case_map[old_cid]
            mapping_kind = 'explicit'
        elif old_cid in new_cases:
            target_cid = old_cid
            mapping_kind = 'identity'
        else:
            # Check exact byte move (unique match with identical expanded SQL + variants + expected blobs)
            cands = [
                cid for cid in head_by_expanded.get(str(oc['expanded_sha256']), [])
                if cid not in old_cases
            ]
            if len(cands) == 1:
                cand_obj = new_cases[cands[0]]
                if (
                    cand_obj['ambient_formats'] == oc['ambient_formats']
                    and cand_obj['expected_variants'] == oc['expected_variants']
                    and cand_obj['expected_blobs'] == oc['expected_blobs']
                ):
                    target_cid = cands[0]
                    mapping_kind = 'exact_move'
                    exact_moves.append({'old_case': old_cid, 'new_case': target_cid})

        for variant in old_variants:
            for stmt in oc['assertions']:
                ord_num = int(stmt['ordinal'])
                key = (old_cid, ord_num, variant)
                if key in explicit_by_old:
                    matches = explicit_by_old[key]
                    if len(matches) > 1:
                        errors.append(
                            f'duplicate mapping for {old_cid}#{ord_num} ({variant}): {len(matches)} entries'
                        )
                        continue
                    m = matches[0]
                    nc = str(m['new_case'])
                    nord = int(m.get('new_ordinal', ord_num))
                    oblig = _default_obligations(oc, stmt, variant)
                    for field in OBLIGATION_FIELDS:
                        if field in m:
                            oblig[field] = str(m[field])
                    rows.append({
                        'ledger_id': f'{old_cid}#{ord_num}@{variant}',
                        'feature_id': oc['feature_id'],
                        'old_case': old_cid,
                        'old_ordinal': ord_num,
                        'new_case': nc,
                        'new_ordinal': nord,
                        'mapping_kind': 'explicit',
                        'old_variant': variant,
                        **oblig,
                    })
                elif target_cid is not None and target_cid in new_cases:
                    nc_obj = new_cases[target_cid]
                    new_variants = [
                        f'{fmt}:{ev}'
                        for fmt in nc_obj['ambient_formats']
                        for ev in (nc_obj['expected_variants'] or ['default'])
                    ]
                    carried = _carried_variant(oc, nc_obj, variant, removed_alternates)
                    if carried not in new_variants:
                        errors.append(
                            f'lost_variant_tuple: {old_cid}#{ord_num} requires variant {carried}, '
                            f'but successor {target_cid} only runs {new_variants}'
                        )
                        continue
                    new_ords = {int(s['ordinal']) for s in nc_obj['assertions']}
                    new_ord: Optional[int] = ord_num if ord_num in new_ords else None
                    if len(oc['assertions']) > len(nc_obj['assertions']):
                        ordinal_map, dropped_session = _map_ordinals(oc['assertions'], nc_obj['assertions'])
                        if ord_num in dropped_session:
                            continue
                        new_ord = ordinal_map.get(ord_num)
                    if new_ord is None or new_ord not in new_ords:
                        errors.append(
                            f'unmapped_ordinal: {old_cid}#{ord_num} ({variant}) has no ordinal {ord_num} '
                            f'in successor {target_cid} (max {max(new_ords) if new_ords else 0})'
                        )
                        continue
                    oblig = _default_obligations(oc, stmt, carried)
                    rows.append({
                        'ledger_id': f'{old_cid}#{ord_num}@{variant}',
                        'feature_id': oc['feature_id'],
                        'old_case': old_cid,
                        'old_ordinal': ord_num,
                        'new_case': target_cid,
                        'new_ordinal': new_ord,
                        'mapping_kind': mapping_kind,
                        'old_variant': variant,
                        **oblig,
                    })
                else:
                    errors.append(
                        f'unmapped_case: {old_cid}#{ord_num} ({variant}) was removed or changed '
                        'without a mapped running successor'
                    )

    ledger: Dict[str, object] = {
        'schema_version': 1,
        'base_sha': base_tree.sha,
        'head_sha': head_tree.sha,
        'diff': diff_entries,
        'exact_moves': exact_moves,
        'old_cases': old_cases,
        'new_cases': new_cases,
        'rows': rows,
        'errors': errors,
    }
    val_errs = validate_ledger(ledger)
    ledger['errors'] = sorted(set(errors + val_errs))
    return ledger
