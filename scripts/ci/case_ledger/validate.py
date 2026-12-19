"""Completeness, uniqueness and obligation checks of a ledger."""
from __future__ import annotations

import collections
from typing import Dict, List, Tuple


OBLIGATION_FIELDS = (
    'setup',
    'data',
    'repetition',
    'state',
    'session',
    'variant',
    'oracle',
    'trigger',
    'defect_sensitivity',
)


def validate_ledger(ledger: Dict[str, object]) -> List[str]:
    """Validate completeness, uniqueness, ordinals, variant tuples, and many-to-one rules."""
    errs: List[str] = []
    old_cases = ledger.get('old_cases', {})
    new_cases = ledger.get('new_cases', {})
    rows = ledger.get('rows', [])

    seen_old: Dict[Tuple[str, int, str], int] = {}
    targets: Dict[Tuple[str, int, str], List[Dict[str, object]]] = collections.defaultdict(list)

    for idx, row in enumerate(rows):
        oc = str(row.get('old_case', ''))
        nc = str(row.get('new_case', ''))
        oord = int(row.get('old_ordinal', 0))
        nord = int(row.get('new_ordinal', 0))
        var = str(row.get('variant', ''))
        old_var = str(row.get('old_variant', var))

        old_key = (oc, oord, old_var)
        if old_key in seen_old:
            errs.append(f'duplicate_row: {oc}#{oord} ({old_var}) appears twice (rows {seen_old[old_key]} and {idx})')
        seen_old[old_key] = idx

        if oc not in old_cases:
            errs.append(f'unknown_old_case: row {idx} names missing old_case {oc}')
        else:
            valid_old = {int(s['ordinal']) for s in old_cases[oc].get('assertions', [])}
            if oord not in valid_old:
                errs.append(f'unknown_old_ordinal: row {idx} names missing {oc}#{oord}')

        if nc not in new_cases:
            errs.append(f'unknown_new_case: row {idx} names missing new_case {nc}')
        else:
            valid_new = {int(s['ordinal']) for s in new_cases[nc].get('assertions', [])}
            if nord not in valid_new:
                errs.append(f'unknown_new_ordinal: row {idx} names missing {nc}#{nord}')
            nc_obj = new_cases[nc]
            new_variants = {
                f'{fmt}:{ev}'
                for fmt in nc_obj.get('ambient_formats', [])
                for ev in (nc_obj.get('expected_variants') or ['default'])
            }
            if var and var not in new_variants:
                errs.append(
                    f'lost_variant_tuple: row {idx} maps {oc}#{oord} ({var}) to {nc}, '
                    f'which only has variants {sorted(new_variants)}'
                )

        targets[(nc, nord, var)].append(row)

    # Many-to-one check: permitted only when all obligation fields match identically
    for tkey, group in targets.items():
        if len(group) <= 1:
            continue
        first = {f: group[0].get(f) for f in OBLIGATION_FIELDS}
        for other in group[1:]:
            diff_fields = [f for f in OBLIGATION_FIELDS if other.get(f) != first[f]]
            if diff_fields:
                errs.append(
                    f'invalid_many_to_one: target {tkey[0]}#{tkey[1]} ({tkey[2]}) merges '
                    f'{group[0].get("old_case")}#{group[0].get("old_ordinal")} and '
                    f'{other.get("old_case")}#{other.get("old_ordinal")} with differing obligations '
                    f'{diff_fields}'
                )

    return sorted(set(errs))
