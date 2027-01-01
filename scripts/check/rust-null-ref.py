#!/usr/bin/env python3
"""Refuse a reference made from a nullable raw-pointer parameter or local.

`&*p`, `&mut *p`, `&(*p).f` and `p.as_ref().unwrap()` of a null pointer are undefined behaviour, and the server dies.
A parameter is refused when no null test comes before the reference and some caller passes null: a literal, a value
with a null branch, a variable or field the caller tests against null, a C caller, or PostgreSQL itself for a callback
argument that scripts/check/rust-null-ref.callbacks names. Calls are followed through wrappers, macro-declared
functions, `use` aliases, fields that hold functions, the numbered host tables and C.
"""
import argparse
from collections import Counter, defaultdict
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent.parent / 'bench/steps'))
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)
from lint_file_cache import apply_nice, map_files
from null_ref_body import LITERAL, SERVER, BRANCH, TESTED
from null_ref_scan import scan_c, scan_rust

RULE = 'null-ref'
BASELINE = 'scripts/check/rust-null-ref.baseline'
CALLBACKS = 'scripts/check/rust-null-ref.callbacks'
MESSAGE = ('the pointer can be null: test it first and say what null means, take `Option<&T>`, or make the caller '
           'unable to pass null')
UNEXPLAINED = 'a row of the baseline needs the reason it is harmless: repair the place, or end the row with the reason'
KINDS = ('literal', 'postgres', 'null branch', 'tested')
LIBRARIES = {'<as>', 'ptr', 'mem', 'slice', 'core', 'std', 'NonNull', 'Box', 'Vec'}


def read_callbacks():
    """slot -> (arity, {position: what PostgreSQL passes}) of the callbacks that PostgreSQL calls with null."""
    path = HERE / Path(CALLBACKS).name
    out = {}
    for line in path.read_text().splitlines() if path.exists() else []:
        if not line or line.startswith('#'):
            continue
        row = line.split('\t')
        if len(row) < 4 or not row[3].strip():
            sys.exit(f'{CALLBACKS}: no reason in the row {line!r}')
        out.setdefault(row[0], (int(row[1]), {}))[1][int(row[2])] = row[3]
    return out


class Program:
    def __init__(self, results, callbacks):
        self.callbacks = callbacks
        self.fns, self.named, self.renames, self.fields = {}, defaultdict(list), {}, defaultdict(set)
        self.slots, self.tables = {}, {}
        values = defaultdict(set)
        for r in results:
            for name, value in r['consts']:
                values[name].add(value)
        self.consts = {name: found.pop() for name, found in values.items() if len(found) == 1}
        for r in results:
            path = r['path']
            for number, fn in enumerate(r['fns']):
                key = path, number
                self.fns[key] = fn
                self.named[fn['name']].append(key)
            self.renames[path] = r['renames']
            self.tables.update(r['tables'])
            self.slots.update(r['slots'])
        seen = defaultdict(set)
        for names in self.renames.values():
            for alias, name in names.items():
                seen[alias].add(name)
        self.aliases = {alias: names.pop() for alias, names in seen.items() if len(names) == 1 and '_' in alias}
        for r in results:
            for field, name, qualifier in r['binds']:
                self.fields[field].add((r['path'], name, qualifier))

    @staticmethod
    def crate(path):
        parts = path.split('/')
        return parts[2] if path.startswith('rust/crates/') else parts[0]

    def narrow(self, path, qualifier, found, name):
        """The candidates that a call from `path` can mean; none when the name does not tell."""
        if len(found) > 1:
            local = [k for k in found if k[0] == path]
            named = [k for k in found if qualifier and qualifier in Path(k[0]).with_suffix('').parts[-2:]]
            crate = [k for k in found if self.crate(k[0]) == self.crate(path)]
            found = named or (local if not qualifier else []) or crate or (found if '_' in name else [])
        elif found and self.crate(found[0][0]) != self.crate(path) and '_' not in name:
            return []
        return found if len(found) <= 3 else []

    def targets(self, path, name, qualifier, how, count):
        """[(function, position of the first argument)] of a call."""
        if qualifier in LIBRARIES:
            return []
        c = self.fns_are_c(path)
        if how == 'field':
            found = []
            for source, bound, bound_qualifier in self.fields.get(name, ()):
                if '_' in name or self.crate(source) == self.crate(path):
                    found += [t for t in self.targets(source, bound, bound_qualifier, 'fn', count) if t not in found]
            return found if len(found) <= 12 else []
        if c and how == 'fn' and name in self.slots:
            table, index = self.slots[name]
            entries = self.tables.get(table, [])
            if index < len(entries):
                entry, entry_qualifier = entries[index]
                found = [k for k in self.named.get(entry, ()) if len(self.fns[k]['params']) == count]
                return [(k, 0) for k in self.narrow('rust/crates/?/', entry_qualifier, found, entry)]
            return []
        name = self.renames.get(path, {}).get(name) or (name not in self.named and self.aliases.get(name)) or name
        method = how == 'method'
        shift = lambda k: 1 if self.fns[k]['params'][:1] == ['self'] and (method or qualifier) else 0
        found = [k for k in self.named.get(name, ())
                 if len(self.fns[k]['params']) == count + shift(k) and (not method or shift(k))]
        if qualifier and qualifier[:1].isupper() and qualifier != 'Self':
            found = [k for k in found if self.fns[k].get('owner') == qualifier]
        same = [k for k in found if self.fns[k]['c'] == c]
        return [(k, shift(k)) for k in self.narrow(path, qualifier, same or found, name)]

    def fns_are_c(self, path):
        return path.endswith(('.c', '.h'))

    def analyze(self):
        seeds, edges = defaultdict(list), defaultdict(list)
        for key, fn in self.fns.items():
            path = key[0]
            for name, qualifier, how, passed, line, texts, needs, known, whole in fn['calls']:
                if all(kind is None and n is None for kind, n in passed):
                    continue
                for target, first in self.targets(path, name, qualifier, how, len(passed)):
                    for j, (kind, n) in enumerate(passed):
                        node = target, j + first
                        where = f'{path}:{line} {fn["name"]} passes {texts[j]}'
                        if kind is not None:
                            env = frozenset((m + first, value) for m, value in enumerate(known) if value is not None)
                            seeds[kind, fn['test']].append((node, env, f'{where} > {name}'))
                        if n is not None:
                            edges[key, n].append((node, self.fns[target]['name'], needs, first, known, whole))
        bound = defaultdict(set)
        for slot in self.callbacks:
            for source, name, qualifier in self.fields.get(slot, ()):
                for key in self.narrow(source, qualifier, list(self.named.get(name, ())), name):
                    bound[key].add(slot)
        for key, fn in self.fns.items():
            for slot, (arity, positions) in self.callbacks.items():
                if len(fn['params']) == arity and (fn['name'].endswith(f'_{slot}') or slot in bound[key]):
                    for position, why in positions.items():
                        where = f'PostgreSQL {slot}: {why}, to {key[0]}:{fn["line"]} {fn["name"]}'
                        seeds[SERVER, fn['test']].append(((key, position), frozenset(), where))
        reached = self.walk(seeds, edges)
        rows = []
        for key, fn in self.fns.items():
            for n, line, detail, needs in fn['sinks']:
                if n is None:
                    rows.append((key[0], line, fn['name'], RULE, detail, 'local', 'nullable initializer'))
                    continue
                for env, (kind, why, test) in reached.get((key, n), {}).items():
                    if allowed(needs, env, self.consts):
                        label = KINDS[kind] + (' (test)' if test else '')
                        rows.append((key[0], line, fn['name'], RULE, detail, label, why))
                        break
        return sorted(set(rows))

    def walk(self, seeds, edges):
        """node -> {literal arguments: (origin kind, chain, test only)}, the strongest origin first."""
        reached = defaultdict(dict)

        def reach(todo, node, env, how):
            envs = reached[node]
            if len(envs) >= 64:
                env = frozenset()
            if env not in envs and frozenset() not in envs:
                envs[env] = how
                todo.append((node, env))

        for test in (False, True):
            for kind in (LITERAL, SERVER, BRANCH, TESTED):
                todo = []
                for node, env, why in sorted(seeds.get((kind, test), ()), key=lambda s: (s[0], sorted(s[1]), s[2])):
                    reach(todo, node, env, (kind, why, test))
                for node, env in todo:
                    why = reached[node][env][1]
                    for target, name, needs, first, known, whole in edges.get(node, ()):
                        if allowed(needs, env, self.consts):
                            held = dict(env)
                            passed = {m + first: value for m, value in enumerate(known) if value is not None}
                            passed.update({m + first: held[n] for m, n in enumerate(whole) if n in held})
                            reach(todo, target, frozenset(passed.items()), (kind, f'{why} > {name}', test))
        return reached


def allowed(needs, env, consts):
    """Can the literal arguments `env` meet every need? A value of another sort (a name for a number) says nothing."""
    held = {n: consts.get(value, value) for n, value in env}
    for n, op, values in needs:
        values = [consts.get(v, v) for v in values]
        value = held.get(n)
        if value is None or {sort_of(v) for v in values} != {sort_of(value)}:
            continue
        if op in ('==', '!='):
            met = (value in values) == (op == '==')
        else:
            left, right = (int(re.match(r'\d+', v)[0]) for v in (value, values[0]))
            met = {'<': left < right, '<=': left <= right, '>': left > right, '>=': left >= right}[op]
        if not met:
            return False
    return True


def sort_of(value):
    return 'bool' if value in ('true', 'false') else 'number' if value[0].isdigit() else 'name'


def sources(root):
    rust = [p for p in sorted((root / 'rust/crates').glob('*/src/**/*.rs'))
            if 'tests' not in p.parts and p.stem not in ('tests', 'test') and not p.stem.endswith('_tests')]
    c = sorted(p for base in ('postgres', 'include') for p in (root / base).rglob('*.[ch]'))
    return [[(p.relative_to(root).as_posix(), p) for p in found] for found in (rust, c)]


def analyze(results, callbacks):
    return Program(results, callbacks).analyze()


def collect(root):
    rust, c = sources(root)
    tools = [HERE / name for name in ('null_ref_scan.py', 'null_ref_body.py', 'rust_src.py')]
    results = map_files('null-ref', tools, rust, scan_rust) + map_files('null-ref-c', tools, c, scan_c)
    return analyze(results, read_callbacks())


def key(row):
    path, _, name, rule, detail = row[:5]
    return f'{path}\t{name}\t{rule}\t{detail}'


def read_baseline(root, base):
    path = root / BASELINE
    if not path.exists() and base:
        with tempfile.TemporaryDirectory() as tree:
            command = ['git', '-C', str(root), 'archive', base, 'rust/crates', 'postgres', 'include']
            archive = subprocess.run(command, check=True, capture_output=True).stdout
            subprocess.run(['tar', '-xf', '-', '-C', tree], check=True, input=archive)
            found = Counter(map(key, collect(Path(tree))))
            return {entry: (count, 'on the base') for entry, count in found.items()}
    rows = (line.split('\t') for line in (path.read_text().splitlines() if path.exists() else []) if line)
    return {'\t'.join(row[:4]): (int(row[4]), ''.join(row[5:])) for row in rows}


def shrink_baseline(root, found, known):
    """Drop the rows that are gone and lower the counts; a new row is written by hand, with its reason."""
    rows = [(entry, min(count, found[entry]), why) for entry, (count, why) in sorted(known.items()) if found[entry]]
    (root / BASELINE).write_text(''.join(f'{entry}\t{count}\t{why}\n' for entry, count, why in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--root', type=Path, default=HERE.parents[1])
    parser.add_argument('--audit', action='store_true', help='list every finding, with the caller that passes null')
    parser.add_argument('--update-baseline', action='store_true', help='drop what is gone; adds nothing')
    parser.add_argument('--base', help='revision to compare with while the tree has no baseline file')
    parser.add_argument('--selftest', action='store_true')
    args = parser.parse_args()
    if args.selftest:
        from null_ref_selftest import selftest
        return selftest(sys.modules[__name__])
    apply_nice()
    rows = collect(args.root)
    if args.audit:
        for row in rows:
            print(*row, sep='\t')
        return 0
    found, known = Counter(map(key, rows)), read_baseline(args.root, args.base)
    if args.update_baseline:
        shrink_baseline(args.root, found, known)
        return 0
    new = found - Counter({entry: count for entry, (count, _) in known.items()})
    for path, line, name, rule, detail, kind, why in rows:
        if key((path, line, name, rule, detail)) in new:
            print(f'{path}:{line}: {rule} in {name}: {detail}: {kind}: {why}: {MESSAGE}')
    unexplained = sorted(entry for entry in found.keys() & known.keys() if not known[entry][1].strip())
    for entry in unexplained:
        print(f'{BASELINE}: {entry}: {UNEXPLAINED}')
    print(f'rust-null-ref: {sum(new.values())} new, {len(unexplained)} without a reason, {sum(found.values())} total')
    return int(bool(new or unexplained))


if __name__ == '__main__':
    sys.exit(main())
