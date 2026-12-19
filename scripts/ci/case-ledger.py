#!/usr/bin/env python3
"""Short-lived, blob-bound case ledger for test consolidation and proof checks.

Diffs merge-base and head with rename detection disabled, closes over SQL
includes (\\i / \\ir), TAP helper libraries, expected variants, isolation specs,
and test manifests, then builds and validates a per-assertion mapping from every
affected old observation to a running successor.

Usage:
  scripts/ci/case-ledger.py build --base REF --head REF [--repo DIR]
      [--mapping JSON] [--dynamic-callers JSON] [--out FILE]
  scripts/ci/case-ledger.py validate --ledger FILE
  scripts/ci/case-ledger.py --selftest
"""
from __future__ import annotations
import argparse
import json
import os
import sys
from typing import List

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
from case_ledger.build import build_ledger
from case_ledger.selftest import selftest
from case_ledger.validate import validate_ledger


def main(argv: List[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--selftest', action='store_true')
    sub = ap.add_subparsers(dest='cmd')

    p_build = sub.add_parser('build', help='build a blob-bound ledger between base and head')
    p_build.add_argument('--repo', default='.')
    p_build.add_argument('--base', required=True)
    p_build.add_argument('--head', default='HEAD')
    p_build.add_argument('--mapping', default=None, help='JSON file with explicit mapping entries')
    p_build.add_argument('--dynamic-callers', default=None, help='JSON file mapping dynamic include sites to literal targets')
    p_build.add_argument('--out', default=None, help='write JSON ledger to FILE (default stdout)')

    p_val = sub.add_parser('validate', help='validate an existing JSON ledger')
    p_val.add_argument('--ledger', required=True)

    args = ap.parse_args(argv)
    if args.selftest:
        return selftest()
    if args.cmd == 'build':
        mapping = json.load(open(args.mapping, encoding='utf-8')) if args.mapping else None
        dyn = json.load(open(args.dynamic_callers, encoding='utf-8')) if args.dynamic_callers else None
        ledger = build_ledger(args.repo, args.base, args.head, explicit_mappings=mapping, dynamic_callers=dyn)
        payload = json.dumps(ledger, indent=2, sort_keys=True) + '\n'
        if args.out:
            os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
            with open(args.out, 'w', encoding='utf-8') as fh:
                fh.write(payload)
        else:
            sys.stdout.write(payload)
        if ledger['errors']:
            for err in ledger['errors']:
                print(f'case-ledger: {err}', file=sys.stderr)
            return 1
        return 0
    if args.cmd == 'validate':
        ledger = json.load(open(args.ledger, encoding='utf-8'))
        errs = validate_ledger(ledger)
        if errs:
            for err in errs:
                print(f'case-ledger: {err}', file=sys.stderr)
            return 1
        print('case-ledger: valid')
        return 0
    ap.print_help()
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
