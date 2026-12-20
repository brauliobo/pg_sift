#!/usr/bin/env python3
"""Selftest for fragmented registration files (<file>.d/*).

Asserts:
1. No duplicate keys exist across fragments of any fragmented registry.
2. Synthetic negative control: a duplicate key across two fragments fails.
3. With --golden DIR: concatenated fragments are byte-identical to DIR/<path>
   (sorted where the reader sorts).
"""

import argparse
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts/lib'))
from fragments import fragment_paths, read_fragments  # noqa: E402

# (relpath, key_mode, sorted_cmp)
# key_mode: 'tsv1' (first tab field), 'tsv2' (first two tab fields), 'line' (whole line), 'none'
REGISTRIES = [
    ('scripts/ci/areas.tsv', 'line', False),
    ('scripts/check/tap-sleeps.allow', 'tsv1', True),
    ('scripts/check/test-budget.allow', 'tsv2', True),
    ('scripts/run/isolation-weights.tsv', 'tsv1', True),
    ('scripts/ci/weights-quick.tsv', 'tsv1', True),
    ('test/mem/owners.tsv', 'none', True),
    ('scripts/ci/format1-skip.txt', 'none', True),
]


def _key_for(line, mode):
    if mode == 'tsv1':
        return line.split('\t', 1)[0]
    if mode == 'tsv2':
        parts = line.split('\t', 2)
        return '\t'.join(parts[:2])
    return line


def check_duplicates(base_path, mode):
    """Return list of duplicate-key error strings across fragments of base_path."""
    if mode == 'none':
        return []
    seen = {}
    errors = []
    for f in fragment_paths(base_path):
        for lineno, raw in enumerate(f.read_text(encoding='utf-8').splitlines(), 1):
            if not raw or raw.startswith('#'):
                continue
            k = _key_for(raw, mode)
            if k in seen:
                prev_f, prev_ln = seen[k]
                errors.append(f'{f.name}:{lineno}: duplicate key {k!r} (first in {prev_f}:{prev_ln})')
            else:
                seen[k] = (f.name, lineno)
    return errors


def _normalize(text, sorted_cmp):
    if not sorted_cmp:
        return text
    lines = text.splitlines(keepends=True)
    comments = []
    body = []
    for ln in lines:
        if ln.startswith('#') or ln == '\n':
            comments.append(ln)
        else:
            body.append(ln)
    return ''.join(sorted(comments) + sorted(body))


def _strip_comments(text):
    return [ln for ln in text.splitlines() if ln and not ln.startswith('#')]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--golden', type=Path, help='directory containing original monolithic files')
    args = ap.parse_args()

    errors = []

    # 1. Synthetic negative control: duplicate key across fragments must fail.
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR', '/dev/shm')) as td:
        base = Path(td) / 'reg.tsv'
        d = Path(td) / 'reg.tsv.d'
        d.mkdir()
        (d / 'a.tsv').write_text('foo\t1\n', encoding='utf-8')
        (d / 'b.tsv').write_text('foo\t2\n', encoding='utf-8')
        dup_errs = check_duplicates(base, 'tsv1')
        if not dup_errs:
            errors.append('negative control failed: duplicate key across fragments was not caught')

    # 2. Check all real registries.
    for rel, mode, sorted_cmp in REGISTRIES:
        p = ROOT / rel
        d = p.with_name(p.name + '.d')
        if not d.is_dir():
            errors.append(f'missing fragment directory: {d.relative_to(ROOT)}')
            continue
        errors.extend(f'{rel}: {e}' for e in check_duplicates(p, mode))
        if args.golden:
            golden_file = args.golden / rel
            if not golden_file.is_file():
                errors.append(f'missing golden file: {golden_file}')
                continue
            got = read_fragments(p)
            exp = golden_file.read_text(encoding='utf-8')
            if sorted_cmp:
                got_norm = _normalize(got, True)
                exp_norm = _normalize(exp, True)
                if got_norm != exp_norm:
                    # Check if comment headers only differ in ordering/placement
                    got_rows = sorted(_strip_comments(got))
                    exp_rows = sorted(_strip_comments(exp))
                    if got_rows != exp_rows:
                        errors.append(f'{rel}: fragment data rows differ from golden ({len(got_rows)} vs {len(exp_rows)})')
                    else:
                        errors.append(f'{rel}: byte mismatch vs golden (headers/blank lines differ)')
            else:
                if got != exp:
                    errors.append(f'{rel}: concatenated fragments are not byte-identical to golden')

    if errors:
        for e in errors:
            print(f'FAIL: {e}', file=sys.stderr)
        return 1
    print(f'registration-fragments: ok ({len(REGISTRIES)} registries)')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
