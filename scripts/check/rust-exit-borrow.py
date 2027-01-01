#!/usr/bin/env python3
"""Refuse RefCell borrows that a PostgreSQL callback can meet while they are alive.

PostgreSQL runs reset, transaction, resource owner, invalidation, error context and exit callbacks from inside
its own functions. So a callback must not borrow a cell, and a cell that a callback borrows must not stay
borrowed over a call into PostgreSQL, also not through a function that lends it to a closure.
"""
import argparse
from collections import Counter, defaultdict
from functools import cache
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path[:0] = [str(Path(__file__).resolve().parents[2] / "bench/steps")]
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from lint_file_cache import apply_nice, map_files
from rust_ffi_safety_lib import FN_HEADER_RE, _fn_body_span, find_balanced, line_index, strip_cfg_test, strip_rs

BASELINE = 'scripts/check/rust-exit-borrow.baseline'
MESSAGE = ('a cleanup callback can run while this cell is borrowed: keep the state in a Cell and take/replace it, '
           'or use try_borrow_mut and give the busy case a defined result')
HELD = ('borrowed over a call into PostgreSQL, which can run the callback that borrows it again: finish the calls into '
        'PostgreSQL first, then borrow to store the result')
UNEXPLAINED = ('a held borrow in the baseline needs the reason the call cannot come back into the cell: repair it at the '
               'owner, or end its row with that reason')
REGISTRAR = re.compile(
    r'\b(?:on_reset|mcxt_reg_cb|on_dsm_detach|before_shmem_exit|on_proc_exit|on_shmem_exit|'
    r'sift_(?:sub)?xact_callback|sift_shm_register_before_exit|Register(?:Sub)?XactCallback|'
    r'RegisterResourceReleaseCallback|CacheRegister\w+Callback|RegisterExprContextCallback)\s*\(')
ASSIGNED = re.compile(r'\b(?:func|callback)\s*[:=]\s*(?:Some\s*\()?([^;,}]*)|\bMemoryContextCallback\s+\w+\s*=\s*\{([^}]*)\}')
# Wrappers and C callback tables pass callbacks on as plain values; the cleanup ones are recognised by name.
CLEANUP = re.compile(r'\w+_(?:reset|release|exit|gone|drop|forget\w*|xact|subxact|xact_end|subxact_\w+)(?:_cb)?(?:_rs)?')
EXPORTED = re.compile(r'export_name\s*=\s*"(\w+)"[^{;]*?\bfn\s+(\w+)')
# Neither imports, generic definitions nor the entries of a table of entry points hand over a callback.
NOT_PASSED = re.compile(r'\b(?:pub(?:\([^)]*\))?\s+)?use\s[^;]*;|\bfn\s+\w+|\b[\w:]+\s+as\s+\*const\s+\(\)\s*(?=,)')
VALUE = re.compile(r'(?<![.\w])([a-z_]\w*)\b(?!\s*(?:\(|::|\.|->))')
HANDS_OVER = re.compile(r'on_reset|mcxt_reg_cb|_shmem_exit|on_proc_exit|on_dsm_detach|xact_callback|XactCallback|'
                        r'ReleaseCallback|register_before_exit|\bfunc\b|\bcallback\b|MemoryContextCallback|CacheRegister')
SUFFIXED = re.compile(r'_(?:reset|release|exit|gone|drop|forget|xact|subxact)')
ACCESS = re.compile(r'\b(\w+)\s*\.\s*((?:with_)?borrow(?:_mut)?|take|replace|set)\s*\(')
LOCAL = re.compile(r'\b(\w+)\s*\.\s*(?:try_)?with\s*\(\s*(?:move\s*)?\|(\w+)\|')
CALL = re.compile(r'(?<![.\w])([a-z_]\w*)\s*(?:::\s*<[^;{}]*?>)?\s*\(')
C_NOISE = re.compile(r'/\*.*?\*/|//[^\n]*|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'', re.S)
# A numbered dispatcher serves many callers; a callback reaches only the arm whose number it passes.
NUMBERED_CALL = re.compile(r'\b(\w*_cb(?:_call|_try)?)\s*\(\s*(\d+)\s*,')
ARM = re.compile(r'^\s*(\d+)\s*=>', re.M)
TURBOFISH = re.compile(r'::\s*<[^<>;(){}]*>')
CLOSURE_PARAM = re.compile(r'\b(\w+)\s*:\s*(?:&\s*(?:mut\s+)?)?(?:(?:impl|dyn)\s+Fn|[A-Z]\b)')
GUARD = re.compile(r'\s*let\s+(?:mut\s+)?(\w+)[^=;]*=\s*(?:&\s*(?:mut\s+)?\*+\s*)?[\w.]+\.(?:try_)?borrow(?:_mut)?\(\s*\)\s*;')
SCRUTINEE = re.compile(r'\s*(?:\w+\s*=\s*|let\s[^=]*=\s*)?(?:match|for|if\s+let|while\s+let)\b')
CLOSURE_HEAD = re.compile(r'(?<!\|)\|[^|(){};]*\|(?!\|)\s*')
CLOSURE_ARGUMENT = re.compile(r'\s*(?:move\s*)?\|')
CLOSURE_CALL = re.compile(r'(?<![.\w])([a-z_]\w*)\s*\(')
METHOD = re.compile(r'\.\s*([a-z_]\w*)\s*(?:::\s*<[^;{}]*?>)?\s*\(')
TRAIT = re.compile(r'\btrait\s+\w+[^{;]*\{')
BLOCK = re.compile(r'(?m)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(impl|trait)\b')
TYPE_NAME = r"(?:&\s*(?:'\w+\s+)?(?:mut\s+)?)?(?:\w+\s*::\s*)*"
IMPLEMENTED = re.compile(rf'\s*{TYPE_NAME}(\w+)')
PARAMETER = re.compile(rf'\b([a-z_]\w*)\s*:\s*{TYPE_NAME}([A-Z]\w*)')
GENERIC = re.compile(r'[<,]\s*([A-Z]\w*)\b')
QUALIFIER = re.compile(r'(\w+|>)\s*::\s*$')
RECEIVER = re.compile(r'(?<![.\w:])([a-z_]\w*)\s*$')
REBOUND = (r'\blet\b[^=;]*\b{0}\b|\|[^|\n]*\b{0}\b[^|\n]*\||\bfor\b[^{{;]*\b{0}\b[^{{;]*\bin\b|'
           r'\b{0}\b[^;{{}}.]*=>')
UNKNOWN = '?::'
MUTABLE = ('borrow_mut', 'with_borrow_mut', 'take', 'replace', 'set')
C_PREPROCESSOR = re.compile(r'^[ \t]*#(?:.*\\\n)*.*$', re.M)


def registered(text):
    args = [text[m.end():find_balanced(text, m.end() - 1, '(', ')')] for m in REGISTRAR.finditer(text)]
    args += [m[1] or m[2] or '' for m in ASSIGNED.finditer(text)]
    return {name for arg in args for name in VALUE.findall(TURBOFISH.sub('', arg))}


def callbacks(text):
    names = registered(text) if HANDS_OVER.search(text) else set()
    if SUFFIXED.search(text):
        names |= {name for name in VALUE.findall(text) if CLEANUP.fullmatch(name)}
    return names


def arm_name(dispatcher, number):
    return f'{re.sub("^sift_rs_|_(?:call|try)$", "", dispatcher)}#{number}'


def c_bodies(text):
    bodies = {}
    for m in re.finditer(r'\b([a-z_]\w*)\s*\(', text):
        after = find_balanced(text, m.end() - 1, '(', ')') + 1
        brace = re.compile(r'\s*\{').match(text, after)
        if brace and m[1] not in ('if', 'for', 'while', 'switch'):
            body = text[brace.end():find_balanced(text, brace.end() - 1, '{', '}')]
            body = NUMBERED_CALL.sub(lambda call: f' {arm_name(call[1], call[2])} (', body)
            bodies[m[1]] = set(re.findall(r'\b[a-z_]\w*(?:#\d+)?', body))
    return bodies


def scan_c(raw):
    text = C_NOISE.sub(' ', raw.decode(errors='replace'))
    text = C_PREPROCESSOR.sub('', text)
    return callbacks(text), c_bodies(text)


def block_end(body, at):
    depth = 0
    for i in range(at, len(body)):
        depth += {'{': 1, '}': -1}.get(body[i], 0)
        if depth < 0:
            return i
    return len(body)


def opening(body, closed):
    depth = 0
    for i in range(closed, -1, -1):
        depth += {')': 1, '(': -1}.get(body[i], 0)
        if not depth:
            return i
    return 0


def statement_end(body, head, at):
    """Where the temporaries of the statement die; a closure that is an argument ends its own."""
    depth = 0
    for i in range(at, len(body)):
        char = body[i]
        if char == '{' and depth <= 0:
            return find_balanced(body, i) if SCRUTINEE.match(body, head) else i
        if char in ';}' and depth <= 0:
            return i
        if char == ')' and depth <= 0 and CLOSURE_ARGUMENT.match(body, opening(body, i) + 1):
            return i
        depth = max(depth + {'(': 1, '[': 1, '{': 1, ')': -1, ']': -1, '}': -1}.get(char, 0), 0)
    return len(body)


def borrowed_span(body, access):
    """The text that runs while the borrow of this access is alive."""
    opened = access.end() - 1
    closed = find_balanced(body, opened, '(', ')')
    if access[2].startswith('with_'):
        return body[opened + 1:closed]
    head = max(body.rfind(char, 0, access.start()) for char in ';{}') + 1
    head = max([head, *(m.end() for m in CLOSURE_HEAD.finditer(body, head, access.start()))])
    guard = GUARD.match(body, head)
    if guard and guard.end() > closed:
        end = block_end(body, guard.end())
        dropped = re.compile(rf'\bdrop\s*\(\s*{guard[1]}\s*\)').search(body, guard.end(), end)
        return body[guard.end():dropped.start() if dropped else end]
    return body[head:statement_end(body, head, closed + 1)]


def closure_arguments(body, scope):
    for m in CLOSURE_CALL.finditer(body):
        argument = body[m.end():find_balanced(body, m.end() - 1, '(', ')')]
        if '|' in argument:
            yield scope.path_call(body, m), m.start(), argument


def distinctive(name):
    """A name that our code gave, not one the standard library also has: it may be followed without its type."""
    return '_' in name and not name.startswith(('as_', 'is_', 'to_', 'into_'))


class Scope:
    """What the text of one function tells about the types of its calls."""

    def __init__(self, owner, generics, header, body):
        self.generics = generics
        self.types = {name: kind for name, kind in PARAMETER.findall(header)
                      if kind not in generics and not re.search(REBOUND.format(name), body)}
        if owner:
            self.types |= {'self': owner, 'Self': owner}

    def path_call(self, text, m):
        """`name`, or `Type::name` as written; `?::name` when the type is a generic parameter or a longer path."""
        found = QUALIFIER.search(text, max(0, m.start() - 80), m.start())
        if not found:
            return m[1]
        kind = self.types.get('Self', 'Self') if found[1] == 'Self' else found[1]
        return f'{UNKNOWN}{m[1]}' if kind == '>' or kind in self.generics else f'{kind}::{m[1]}'

    def method_call(self, text, m):
        """`.name`, or `Type.name` on `self` or on a parameter of a known type."""
        found = RECEIVER.search(text, max(0, m.start() - 80), m.start())
        return f'{self.types.get(found[1], "") if found else ""}.{m[1]}'


def calls_in(text, scope):
    """Called names; a method counts only when a trait of ours declares it."""
    text = TURBOFISH.sub('', text)
    paths = {scope.path_call(text, m) for m in CALL.finditer(text)}
    return sorted(paths | {scope.method_call(text, m) for m in METHOD.finditer(text)})


def impl_blocks(text):
    """(start, end, implemented type, generic names) of every impl and trait block; a trait has no type."""
    arrows = text.replace('->', '  ')
    for m in BLOCK.finditer(text):
        opened = text.find('{', m.end())
        head = arrows[m.end():opened]
        generics = set()
        if head.lstrip().startswith('<'):
            closed = find_balanced(head, head.index('<'), '<', '>')
            generics, head = set(GENERIC.findall(head[:closed])), head[closed + 1:]
        owner = IMPLEMENTED.match(re.split(r'\bfor\b', re.split(r'\bwhere\b', head)[0])[-1])
        yield opened, find_balanced(text, opened), owner[1] if owner and m[1] == 'impl' else '', generics


def trait_methods(text):
    blocks = (text[m.end():find_balanced(text, m.end() - 1)] for m in TRAIT.finditer(text))
    return {name for block in blocks for name in FN_HEADER_RE.findall(block)}


def scan_rust(raw):
    source = raw.decode()
    exported = {name: export for export, name in EXPORTED.findall(source)}
    text = strip_cfg_test(strip_rs(source))
    line = None
    cells = set(re.findall(r'\b(\w+)\s*:\s*(?:\w+::)*RefCell\s*<', text))
    functions, declared, holds, closures = [], set(), [], []
    blocks, bodies = list(impl_blocks(text)), []
    for m in FN_HEADER_RE.finditer(text):
        start, end = _fn_body_span(text, m)
        if start < 0:
            declared.add(m[1])
            continue
        body = text[start:end]
        header = text[m.start():start]
        around = max((b for b in blocks if b[0] < m.start() < b[1]), default=None, key=lambda b: b[0])
        if around and any(around[0] < opened < m.start() < closed for opened, closed in bodies):
            around = None
        bodies.append((start, end))
        owner = around[2] if around else None
        qualifiers = text[max(text.rfind(char, 0, m.start()) for char in ';{}') + 1:m.start()]
        bare = owner is None or bool(re.search(r'\bextern\b', qualifiers))
        generics = set(GENERIC.findall(header.split('(')[0])) | (around[3] if around else set())
        scope = Scope(owner, generics, header, body)
        params = set(CLOSURE_PARAM.findall(header))
        def part(names, begin, stop):
            nonlocal line
            accesses = []
            for access in ACCESS.finditer(body, begin, stop):
                line = line or line_index(text)
                obj, op = access.groups()
                cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(obj, obj)
                if op not in ('take', 'replace', 'set') or cell in cells:
                    accesses.append((line(start + access.start()), cell, op))
            calls = set(calls_in(body[begin:stop], scope))
            functions.append((m[1], names, m.start(), calls, accesses, owner, bare))

        for access in ACCESS.finditer(body):
            obj, op = access.groups()
            cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(obj, obj)
            if op.endswith(('borrow', 'borrow_mut')) or (op in ('take', 'replace', 'set') and cell in cells):
                line = line or line_index(text)
                span = borrowed_span(body, access) if 'borrow' in op else ''
                lends = any(re.search(rf'(?<![.\w]){name}\b', span) for name in params)
                if 'borrow' in op:
                    at = line(start + access.start())
                    spanned = sorted(set(calls_in(span, scope)) - params)
                    holds.append((m.start(), at, cell, op in MUTABLE, spanned, lends))
        for name, at, argument in closure_arguments(body, scope):
            line = line or line_index(text)
            closures.append((m.start(), line(start + at), name, calls_in(argument, scope)))
        part({m[1], exported.get(m[1], m[1])}, 0, len(body))
        if re.search(r'_cb(?:_try)?$', m[1]) and 'match id' in body:
            arms = [*ARM.finditer(body)]
            for arm, after in zip(arms, [*arms[1:], None]):
                part({arm_name(m[1], arm[1])}, arm.end(), after.start() if after else len(body))
    return callbacks(NOT_PASSED.sub('', text)), functions, declared, trait_methods(text), holds, closures


def scan(path, raw):
    return scan_rust(raw) if path.endswith('.rs') else scan_c(raw)


def c_roots(units):
    bodies = {}
    todo = []
    for names, functions in units:
        bodies.update(functions)
        todo += names
    seen = set()
    while todo:
        name = todo.pop()
        if name not in seen:
            seen.add(name)
            todo += bodies.get(name, ())
    return {name for name in seen if name.startswith('sift_') or CLEANUP.fullmatch(name) or '#' in name}


def crate(path):
    return path.split('/')[2]


class Calls:
    def __init__(self, rust):
        self.traits = set().union(*(traits for _, (_, _, _, traits, *_) in rust))
        self.by_name = defaultdict(list)
        self.typed = defaultdict(list)
        self.body = {}
        self.bare = set()
        for path, (_, functions, *_) in rust:
            for name, names, at, calls, accesses, owner, bare in functions:
                for alias in names:
                    key = path, at, alias
                    self.by_name[alias].append(key)
                    self.typed[owner, alias].append(key)
                    self.body[key] = name, calls, accesses
                    if bare:
                        self.bare.add(key)

    def typed_choices(self, qualifier, method):
        return qualifier and self.typed.get((qualifier, method))

    def plain(self, name):
        """The name as C declares it: a path that names no function of one of our types."""
        qualifier, _, method = name.rpartition('::')
        return name if self.typed_choices(qualifier, method) else method

    def targets(self, path, name):
        """Every function a call can run: all implementations for a trait method, else what the name resolves to."""
        *qualifier, method = re.split(r'::|\.', name)
        qualifier = ''.join(qualifier)
        if method in self.traits and distinctive(method):
            return self.typed_choices(qualifier, method) or self.by_name.get(method, [])
        return [] if '.' in name else self.direct(path, name, anywhere=distinctive(method))

    @cache
    def direct(self, path, name, anywhere=False):
        """What a path call runs. A type of ours that defines the name decides; without one, the name alone does."""
        qualifier, _, method = name.rpartition('::')
        if choices := self.typed_choices(qualifier, method):
            return [k for k in choices if k[0] == path] or [k for k in choices if crate(k[0]) == crate(path)] or choices
        choices = self.by_name.get(method, ())
        near = [k for k in choices if k[0] == path] or [k for k in choices if crate(k[0]) == crate(path)]
        targets = near or (choices if anywhere or method.startswith('sift_') else [])
        if len(targets) != 1 or (not qualifier or qualifier.islower()) and targets[0] not in self.bare:
            return []
        return targets


def reachable(calls, roots):
    todo = [(key, alias) for alias in sorted(roots) for key in calls.by_name.get(alias, ())]
    seen = {}
    while todo:
        key, root = todo.pop()
        if key in seen:
            continue
        seen[key] = root
        todo += [(target, root) for name in sorted(calls.body[key][1]) for target in calls.direct(key[0], name)]
    rows = {}
    for (path, at, alias), root in sorted(seen.items()):
        name, _, accesses = calls.body[path, at, alias]
        for line, cell, op in accesses:
            rows.setdefault((path, line, cell, op, name), root)
    return sorted((*row, root) for row, root in rows.items())


def entering(calls, external):
    """Functions that reach a function of PostgreSQL, or one of our C functions that can."""
    callers, todo = defaultdict(list), []
    for key, (_, names, _) in calls.body.items():
        if any(calls.plain(name) in external for name in names):
            todo.append(key)
        for name in names:
            for target in calls.targets(key[0], name):
                callers[target].append(key)
    found = set()
    while todo:
        key = todo.pop()
        if key not in found:
            found.add(key)
            todo += callers[key]
    return found


def held(rust, calls, rows, external):
    """Borrows of a cell that a callback borrows, alive over a call into PostgreSQL."""
    inside = entering(calls, external)
    taken = {}
    for path, _, cell, op, _, root in rows:
        previous = taken.get((crate(path), cell), (root, False))
        taken[crate(path), cell] = previous[0], previous[1] or op in MUTABLE
    first = lambda path, names: next(
        (calls.plain(n) for n in names
         if calls.plain(n) in external or any(key in inside for key in calls.targets(path, n))), None)
    names_at = {(path, at): name for path, (_, functions, *_) in rust for name, _, at, *_ in functions}
    found, lenders = [], {}
    for path, (*_, holds, _) in rust:
        for at, line, cell, mutable, spanned, lends in holds:
            if (crate(path), cell) not in taken or not (mutable or taken[crate(path), cell][1]):
                continue
            if lends:
                lenders[path, at] = cell
            if into := first(path, spanned):
                found.append((path, line, cell, 'held', names_at[path, at], f'{into}, borrowed by {taken[crate(path), cell][0]}'))
    for path, (*_, closures) in rust:
        for at, line, name, spanned in closures:
            lender = next((k for k in calls.direct(path, name) if k[:2] in lenders), None)
            if lender and (cell := lenders[lender[:2]]) and (into := first(path, spanned)):
                root = taken[crate(lender[0]), cell][0]
                found.append((path, line, cell, 'held', names_at[path, at], f'{into}, borrowed by {root}'))
    return found


def analyze(results, quiet=frozenset()):
    rust = [(path, value) for path, value in results if path.endswith('.rs')]
    roots = c_roots(value for path, value in results if not path.endswith('.rs'))
    for _, (names, *_) in rust:
        roots |= names
    calls = Calls(rust)
    rows = reachable(calls, roots)
    declared = set().union(*(declared for _, (_, _, declared, *_) in rust))
    return rows + held(rust, calls, rows, declared - calls.by_name.keys() - calls.traits - quiet)


def quiet_calls(root):
    """The C functions declared to Rust that c-raises proves unable to raise."""
    spec = spec_from_file_location('c_raises', HERE / 'c-raises.py')
    module = module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    proved = {row.split('\t')[0] for row in (root / module.QUIET).read_text().splitlines()}
    return proved | module.declarations(root).keys() - module.analyse(root)[0].keys()


def collect(root):
    paths = [*(root / 'rust/crates').glob('sift-*/src/**/*.rs'), *(root / 'postgres').rglob('*.[ch]')]
    files = [(p.relative_to(root).as_posix(), p) for p in sorted(paths)]
    results = map_files('exit-borrow', [Path(__file__), HERE / 'rust_ffi_safety_lib.py'], files, scan)
    return analyze(list(zip((p for p, _ in files), results)), quiet_calls(root))


def key(row):
    path, _, cell, op, name, _ = row
    return f'{path}\t{name}\t{cell}\t{op}'


def read_baseline(root, base):
    """Row -> (count, the reason a held borrow is harmless)."""
    path = root / BASELINE
    if not path.exists() and base:
        with tempfile.TemporaryDirectory() as tree:
            archive = subprocess.run(['git', '-C', str(root), 'archive', base, 'rust/crates', 'postgres', 'include',
                                      'scripts/check'], check=True, capture_output=True).stdout
            subprocess.run(['tar', '-xf', '-', '-C', tree], check=True, input=archive)
            return {entry: (count, 'at the base') for entry, count in Counter(map(key, collect(Path(tree)))).items()}
    rows = (line.split('\t') for line in (path.read_text().splitlines() if path.exists() else []))
    return {'\t'.join(row[:4]): (int(row[4]), ''.join(row[5:])) for row in rows}


def write_baseline(root, found, known):
    rows = ((entry, count, known.get(entry, (0, ''))[1]) for entry, count in sorted(found.items()))
    (root / BASELINE).write_text(''.join(f'{e}\t{n}\t{why}\n' if why else f'{e}\t{n}\n' for e, n, why in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=HERE.parents[1])
    parser.add_argument('--audit', action='store_true', help='list every access reachable from a callback')
    parser.add_argument('--update-baseline', action='store_true', help='rewrite the counts, keeping the reasons')
    parser.add_argument('--base', help='revision to compare with while the tree has no baseline file')
    parser.add_argument('--selftest', action='store_true')
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    apply_nice()
    rows = collect(args.root)
    if args.audit:
        for row in rows:
            print(*row, sep='\t')
        return 0
    found = Counter(map(key, rows))
    known = read_baseline(args.root, None if args.update_baseline else args.base)
    if args.update_baseline:
        write_baseline(args.root, found, known)
        return 0
    new = found - Counter({entry: count for entry, (count, _) in known.items()})
    for path, line, cell, op, name, root in rows:
        if key((path, line, cell, op, name, root)) in new:
            what = f'{cell} in {name} is {HELD} (first call: {root})' if op == 'held' else \
                f'{cell}.{op}() in {name}, reached from callback {root}: {MESSAGE}'
            print(f'{path}:{line}: {what}')
    unexplained = sorted(e for e in found.keys() & known.keys() if e.endswith('\theld') and not known[e][1])
    for entry in unexplained:
        print(f'{BASELINE}: {entry}: {UNEXPLAINED}')
    print(f'rust-exit-borrow: {sum(new.values())} new, {len(unexplained)} without a reason, {sum(found.values())} total')
    return int(bool(new or unexplained))


def selftest():
    rust = '''
thread_local! { static STATE: RefCell<u32> = RefCell::new(0); }
fn arm(cx: Cx) { cx.on_reset(gone, null()); sift_xact_callback(Some(at_end), null()); }
fn gone() { clear(); }
fn clear() { STATE.with(|c| *c.borrow_mut() = 0); }
fn at_end() { STATE.with_borrow(|v| v); }
fn sift_from_c() { STATE.take(); }
fn track_xact() { STATE.with(|c| c.borrow_mut()); }
fn safe_cb() { STATE.with(|c| c.try_borrow_mut().is_ok()); }
fn arm_safe(cx: Cx) { cx.on_reset(safe_cb, null()); }
use other::{pin_track_xact};
fn pin_track_xact() { STATE.with(|c| c.borrow_mut()); }
fn adopt(cx: Cx) { wrapper(cx, cached_gone); }
fn cached_gone() { STATE.set(1); }
#[unsafe(export_name = "sift_rs_release_cb")]
fn renamed_release() { STATE.replace(2); }
fn with_gone<R>(f: impl FnOnce() -> R) -> R { STATE.with(|c| c.borrow_mut()); f() }
static TABLE: [*const (); 1] = [table_forget as *const (),];
fn table_forget() { STATE.with(|c| c.borrow_mut()); }
fn lend<R>(f: impl FnOnce(&mut u32) -> R) -> R { STATE.with(|c| f(&mut c.borrow_mut())) }
fn lends_over_pg() { lend(|v| elog()); }
fn lends_only() { lend(|v| *v += 1); }
fn holds_over_pg() { STATE.with_borrow_mut(|v| host.read_page()); }
fn guard_over_pg(c: &Cell) { let g = STATE.with(|c| { let mut g = c.borrow_mut(); bridge_step(); }); }
fn dropped_first(c: &Cell) { STATE.with(|c| { let g = c.borrow_mut(); drop(g); elog(); }); }
fn temporary_in_closure() { if let Some(x) = STATE.with(|c| c.borrow_mut().checked_add(1)) { elog(); } }
fn scrutinee(c: &Cell) { STATE.with(|c| match c.borrow().checked_add(1) { _ => elog() }); }
fn bridge_step() { elog() }
fn lend_named<R>(elog: impl FnOnce(&mut u32) -> R) -> R { STATE.with(|c| elog(&mut c.borrow_mut())) }
trait Host { fn read_page(&self); }
impl Host for H { fn read_page(&self) { elog() } }
extern "C" { fn elog(); }
fn sift_rs_x_cb_try(id: u32) {
    match id {
        1 => { STATE.with(|c| c.borrow()); }
        2 => { STATE.with(|c| c.borrow_mut()); }
        _ => {}
    }
}
struct Rel; struct Pool; struct Quiet; struct Loud;
impl Rel { fn drain() {} fn shut() { STATE.with(|c| c.borrow_mut()); } }
impl Pool { fn drain() { STATE.with(|c| c.borrow_mut()); } fn keep(self) { STATE.with(|c| c.borrow_mut()); } }
impl Other { fn only_here() { STATE.with(|c| c.borrow_mut()); } }
fn arm_typed(cx: Cx) { cx.on_reset(typed_xact, null()); cx.on_reset(untyped_xact, null()); }
fn typed_xact() { Rel::drain(); Rel::shut(); other::keep(1); }
fn untyped_xact<T: Make>() { T::only_here(); }
trait Flush { fn flush_all(&self) {} }
impl Flush for Quiet { fn flush_all(&self) {} }
impl Flush for Loud { fn flush_all(&self) { elog() } }
fn holds_quiet(q: &Quiet) { STATE.with_borrow_mut(|v| q.flush_all()); }
fn holds_loud(q: &Loud) { STATE.with_borrow_mut(|v| q.flush_all()); }
fn holds_dyn(q: &dyn Flush) { STATE.with_borrow_mut(|v| q.flush_all()); }
fn holds_rebound(q: &Quiet) { STATE.with_borrow_mut(|v| { let q = other(); q.flush_all() }); }
impl Quiet { fn holds_self(&self) { STATE.with_borrow_mut(|v| self.flush_all()); } }
'''
    c = '''
static void hook(XactEvent e, void *a) { helper(); }
#define HOST ((void (*)(void)) table[1])
static void helper(void) { sift_from_c(); sift_rs_release_cb(); /* track_xact() */ }
static void x_cb_call(uint32 id) { sift_rs_x_cb_try(id); }
static void gone(void *a) { x_cb_call(1, a); }
static void arm(void) { sift_xact_callback(hook, NULL); cb.func = gone; }
'''
    rows = analyze([('rust/crates/sift-pg-x/src/a.rs', scan('a.rs', rust.encode())),
                    ('postgres/a.c', scan('a.c', c.encode()))])
    assert sorted((name, op) for _, _, _, op, name, _ in rows if op != 'held') == [
        ('at_end', 'with_borrow'), ('cached_gone', 'set'), ('clear', 'borrow_mut'), ('only_here', 'borrow_mut'),
        ('renamed_release', 'replace'), ('shut', 'borrow_mut'), ('sift_from_c', 'take'),
        ('sift_rs_x_cb_try', 'borrow')], sorted(rows)
    assert sorted(name for _, _, _, op, name, _ in rows if op == 'held') == [
        'guard_over_pg', 'holds_dyn', 'holds_loud', 'holds_over_pg', 'holds_rebound', 'lends_over_pg',
        'scrutinee'], sorted(rows)
    with tempfile.TemporaryDirectory() as tree:
        (Path(tree) / BASELINE).parent.mkdir(parents=True)
        entries = Counter({'a.rs\tf\tSTATE\theld': 2, 'a.rs\tg\tSTATE\tset': 1})
        write_baseline(Path(tree), entries, {'a.rs\tf\tSTATE\theld': (1, 'memory copies only')})
        assert read_baseline(Path(tree), None) == {
            'a.rs\tf\tSTATE\theld': (2, 'memory copies only'), 'a.rs\tg\tSTATE\tset': (1, '')}
    print('rust-exit-borrow: selftest ok')
    return 0


if __name__ == '__main__':
    sys.exit(main())
