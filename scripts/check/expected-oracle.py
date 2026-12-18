#!/usr/bin/env python3
"""check-expected-oracle.py [--selftest] [FILE...]   an expected output that records a failed comparison is a test that passes on a bug.

A regression test compares two plans or two engines in SQL and prints the verdict in a column (agree, same, equal, match, ok, identical,
equivalent, passed, or a name made of such words: rows_agree, same_order). The expected file is accepted from the first run; a verdict
of f / false in it pins the disagreement as the right answer. Lint fails on
  - a cell f / false or empty (a NULL: the comparison did not say yes) in an oracle column of a table or an expanded record, and
  - a cell with the word FAIL, FAILED, MISMATCH, DIFFERENT or a DIFF(...) verdict in any result column.
A verdict that is f on purpose (a test of an operator that must not match, scores that differ within a stated bound) is listed in
scripts/check/expected-oracle.allow, one `file:column<TAB>hits<TAB>reason` a row: the exact number of cells, so a new one in the same column fails and is read."""
import re, sys, glob, os

ORACLE = {'bounded', 'agree', 'agrees', 'agreed', 'same', 'equal', 'equals', 'match', 'matches', 'matched', 'ok', 'identical', 'equivalent', 'passed', 'pass'}
BAD_CELL = re.compile(r'\b(?:FAIL|FAILED|MISMATCH|DIFFERENT)\b|\bDIFF\(\s*[^)\s][^)]*\)')
FALSE = {'f', 'false'}
SEP = re.compile(r'^-+(\+-+)+$|^-+$')
ROW_END = re.compile(r'^\(\d+ rows?\)$')
RECORD = re.compile(r'^-\[ RECORD \d+ \]-+')
WRAPPED = re.compile(r'\+\||\+$')


def oracle_name(name):
    return any(t in ORACLE for t in re.split(r'[^a-z0-9]+', name.lower()) if t)


def cells(line):
    return [c.strip() for c in line.split('|')]


def scan(path):
    return scan_text(open(path, encoding='utf-8', errors='replace').read())


def scan_text(text):
    """Yield (line number, column, cell, why) for every hit of the text of one expected file."""
    lines = text.split('\n')
    i = 0
    while i < len(lines):
        l = lines[i]
        if RECORD.match(l):  # \x on: `name | value` rows until the next record or a blank line
            i += 1
            while i < len(lines) and lines[i].strip() and not RECORD.match(lines[i]):
                if '|' in lines[i]:
                    name, _, val = lines[i].partition('|')
                    name, val = name.strip(), val.strip()
                    yield from verdict(i + 1, name, val)
                i += 1
            continue
        if i + 1 < len(lines) and SEP.match(lines[i + 1]) and '|' in l and not l.startswith(('--', '+')) and '+' in lines[i + 1]:
            names = cells(l)
            i += 2
            more = False        # a value of several lines: a cell of the line before ends with `+` (`+|` mid-line, `+` last) and the next one holds the rest
            while i < len(lines) and lines[i].strip() and not ROW_END.match(lines[i]):
                row = cells(lines[i])
                if len(row) == len(names) and not more:
                    for n, v in zip(names, row):
                        yield from verdict(i + 1, n, v)
                more = WRAPPED.search(lines[i].rstrip()) is not None
                i += 1
            continue
        i += 1


def verdict(n, name, val):
    if oracle_name(name) and val.lower() in FALSE:
        yield (n, name, val, 'oracle column is false')
    elif oracle_name(name) and val == '':
        yield (n, name, 'NULL', 'oracle column is NULL')
    m = BAD_CELL.search(val)
    if m:
        yield (n, name, val[:60], f'result cell holds {m.group(0)}')


def allowed(root):
    p = os.path.join(root, 'scripts/check/expected-oracle.allow')
    out = {}
    if os.path.exists(p):
        for l in open(p):
            if l.strip() and not l.startswith('#'):
                k, _, rest = l.rstrip('\n').partition('\t')
                n, _, why = rest.partition('\t')
                if not n.isdigit() or not why.strip():
                    sys.exit(f'{p}: "{k}" wants file:column<TAB>hits<TAB>reason')
                out[k] = (int(n), why)
    return out


def selftest():
    cases = [  # (text, expected number of hits)
        (' a | agree\n---+------\n 1 | t\n(1 row)\n', 0),
        (' a | agree\n---+------\n 1 | f\n(1 row)\n', 1),
        (' rows_same | n\n-----------+---\n f         | 3\n(1 row)\n', 1),
        (' a | verdict\n---+--------\n 1 | MISMATCH 3 rows\n(1 row)\n', 1),
        (' a | verdict\n---+--------\n 1 | different\n(1 row)\n', 0),  # lower case: a word of the data, not of a verdict
        ('-[ RECORD 1 ]--\nidentical | f\nn         | 1\n', 1),
        (' a | has_match\n---+------\n 1 | t\n 2 | t\n(2 rows)\n', 0),
        (' a | okay\n---+------\n 1 | f\n(1 row)\n', 0),  # `okay` is not an oracle word
        ('-- agree is f here\nSELECT 1;\n', 0),
        (' a | agree\n---+------\n 1 | \n(1 row)\n', 1),                                            # NULL
        ('-[ RECORD 1 ]--\nsame | \nn    | 1\n', 1),
        (' pushed | same |  result  \n--------+------+----------\n t      | t    | (0,2000)+\n        |      | (1,2000)\n(1 row)\n', 0),   # the rest of a value of several lines is no NULL
        (' pushed | same |  result  \n--------+------+----------\n t      |      | (0,2000)+\n        |      | (1,2000)\n(1 row)\n', 1),
        (' q   | same | got\n-----+------+-----\n a  +| t    | 1\n b   |      | \n(1 row)\n', 0),                       # a wrapped cell of a column not the last
        (' q   | same | got\n-----+------+-----\n a  +| f    | 1\n b   |      | \n(1 row)\n', 1),
        ('  q   | same \n------+------\n a+   | t\n b    | \n(2 rows)\n', 1),       # a value that ends with + is no wrap
        (' case | status\n------+--------\n q1   | DIFF(3)\n(1 row)\n', 1),
        (' case | status\n------+----------\n q1   | DIFF(1,2)\n(1 row)\n', 1),
        ('-[ RECORD 1 ]--\nstatus | DIFF(2)\n', 1),
        ("SELECT 'DIFF(' || d || ')';\n status\n--------\n OK\n(1 row)\n", 0),
    ]
    bad = 0
    for n, (text, want) in enumerate(cases):
        got = len(list(scan_text(text)))
        if got != want:
            print(f'selftest case {n}: {got} hits, want {want}', file=sys.stderr)
            bad += 1
    print('check-expected-oracle: selftest ' + ('FAILED' if bad else 'ok'))
    return 1 if bad else 0


def main(a):
    if a[:1] == ['--selftest']:
        return selftest()
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..')
    os.chdir(root)
    files = a or sorted(glob.glob('test/expected/**/*.out', recursive=True))
    allow = allowed('.')
    hits, seen = 0, {}
    for f in files:
        for n, col, cell, why in scan(f):
            seen.setdefault(f'{f}:{col}', []).append((n, cell, why))
    for k, h in seen.items():
        if k in allow and allow[k][0] == len(h):
            continue
        hits += len(h)
        for n, cell, why in h:
            print(f'{k.rpartition(":")[0]}:{n}: column "{k.rpartition(":")[2]}" = {cell}: {why}')
        if k in allow:
            print(f'{k}: scripts/check/expected-oracle.allow lists {allow[k][0]} hit(s), the file has {len(h)}')
    if not a:       # an allow row is judged against the whole suite, not against the files named
        for k in allow:
            if k not in seen:
                hits += 1
                print(f'{k}: scripts/check/expected-oracle.allow lists a column that has no hit any more: remove the row')
    if hits:
        print(f'check-expected-oracle: {hits} hit(s): a verdict that disagrees is a bug the expected file pins; fix the code or the test, '
              'or list file:column and the exact number of cells in scripts/check/expected-oracle.allow with the reason', file=sys.stderr)
    return 1 if hits else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
