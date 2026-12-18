#!/usr/bin/env python3
"""Recursive tree-relative inventory of pg_regress alternate expected outputs.

Resolves exact test/sql/<name>.sql paths before matching numeric _<N> suffixes so
ordinary outputs like agg/flat_rewrites_consolidated_2.out or compat/format_20_21.out
are never treated as alternates.
"""
import argparse
import os
import re
import subprocess
import sys

ALT_RE = re.compile(r'^(.+)_([0-9]+)$')
SQL_PREFIX = 'test/sql/'
EXP_PREFIX = 'test/expected/'


def git_paths(rev=None, cwd=None):
    if rev:
        cmd = ['git', 'ls-tree', '-r', '-z', '--name-only', rev, '--', 'test/sql', 'test/expected']
    else:
        cmd = ['git', 'ls-files', '-z', '--', 'test/sql', 'test/expected']
    res = subprocess.run(cmd, cwd=cwd, capture_output=True, check=True)
    paths = [p.decode('utf-8', 'surrogateescape') for p in res.stdout.split(b'\0') if p]
    if not rev:
        base = cwd or '.'
        paths = [p for p in paths if os.path.isfile(os.path.join(base, p))]
    return paths


def classify(rev=None, cwd=None):
    sql_stems = set()
    exp_stems = set()
    for p in git_paths(rev=rev, cwd=cwd):
        if p.startswith(SQL_PREFIX) and p.endswith('.sql'):
            sql_stems.add(p[len(SQL_PREFIX):-4])
        elif p.startswith(EXP_PREFIX) and p.endswith('.out'):
            exp_stems.add(p[len(EXP_PREFIX):-4])

    alternates = {}
    missing_base = []
    for rel in sorted(exp_stems):
        if rel in sql_stems:
            continue
        m = ALT_RE.fullmatch(rel)
        if not m:
            continue
        base, num = m.group(1), int(m.group(2))
        path = f'{EXP_PREFIX}{rel}.out'
        if base in exp_stems:
            alternates.setdefault(base, {})[num] = path
        else:
            missing_base.append(path)
    return {
        'sql_stems': sql_stems,
        'exp_stems': exp_stems,
        'alternates': alternates,
        'missing_base': missing_base,
    }


def alternate_paths(info):
    return sorted(p for nums in info['alternates'].values() for p in nums.values())


def allow_orphans(allow_path, rev=None, cwd=None):
    if not os.path.isfile(allow_path):
        return []
    live = set()
    with open(allow_path, encoding='utf-8') as fh:
        for line in fh:
            line = line.rstrip('\n')
            if not line:
                continue
            parts = line.split('\t')
            if parts[0] != 'removed':
                live.add(parts[0])
    alts = set(alternate_paths(classify(rev=rev, cwd=cwd)))
    return sorted(live - alts)


def main(argv=None):
    ap = argparse.ArgumentParser(description='Classify pg_regress alternate expected outputs.')
    ap.add_argument('cmd', choices=['alternates', 'bases', 'missing-base', 'for-base', 'allow-orphans'])
    ap.add_argument('base', nargs='?', help='Base test name for for-base')
    ap.add_argument('--rev', default=None, help='Git tree-ish to inspect instead of the working tree')
    ap.add_argument('--allow', default='scripts/check/alternates.allow', help='Allowlist path for allow-orphans')
    args = ap.parse_args(argv)

    if args.cmd == 'allow-orphans':
        for p in allow_orphans(args.allow, rev=args.rev):
            print(p)
        return 0

    info = classify(rev=args.rev)
    if args.cmd == 'alternates':
        for p in alternate_paths(info):
            print(p)
    elif args.cmd == 'bases':
        for b in sorted(info['alternates']):
            print(b)
    elif args.cmd == 'missing-base':
        for p in info['missing_base']:
            print(p)
    elif args.cmd == 'for-base':
        if not args.base:
            ap.error('for-base requires a BASE argument')
        for _, p in sorted(info['alternates'].get(args.base, {}).items()):
            print(p)
    return 0


if __name__ == '__main__':
    sys.exit(main())
