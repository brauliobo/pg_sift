#!/usr/bin/env python3
"""Refuse RefCell borrows that a PostgreSQL callback can meet while they are alive.

PostgreSQL runs reset, transaction, resource owner, invalidation, error context and exit callbacks from inside
its own functions. So a callback must not borrow a cell, and a cell that a callback borrows must not stay
borrowed over a call into PostgreSQL, also not through a function that lends it to a closure. The cell may be a
static, or a field of the type the callback casts its argument to, including through release_on_reset and drop_box. A `StateCell`
lends its value to a closure only, and that closure must not call PostgreSQL at all: every call in it has to be
one that this script can follow to its end, a C function that cannot raise, or one of the reads listed in
`rust-exit-borrow.reads`.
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
READS = 'scripts/check/rust-exit-borrow.reads'
MESSAGE = ('a cleanup callback can run while this cell is borrowed: keep the state in a Cell and take/replace it, '
           'or use try_borrow_mut and give the busy case a defined result')
HELD = ('borrowed over a call into PostgreSQL, which can run the callback that borrows it again: finish the calls into '
        'PostgreSQL first, then borrow to store the result')
CLOSURE = ('called in a `StateCell::with_data` closure: a raise there leaves the cell borrowed for the callbacks that '
           'follow; make the call outside the closure and pass its result in')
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
OWN_VALUE = re.compile(r"\s*&?\s*(?:'\w+\s+)?(?:mut\s+)?self\b.*", re.S)
LOCAL_CLOSURE = re.compile(r'\blet\s+(?:mut\s+)?([a-z_]\w*)\s*(?::[^=;]*)?=\s*(?:move\s*)?\|')
STATE = re.compile(r'\b(\w+)\s*\.\s*with_data\s*\(')
STATE_TYPE = re.compile(r'\b([A-Z_]\w*)\s*:\s*(?:\w+::)*StateCell\s*<\s*(?:\w+::)*(\w+)')
STATE_PARAM = re.compile(r'\s*(?:move\s*)?\|\s*(?:mut\s+)?(\w+)')
PATH_VALUE = re.compile(r'\s*((?:\w+::)*[a-z_]\w*)\s*$')
MACRO_ENTRY = re.compile(r'\s*(?:->\s*[^;{=]+?)?=>\s*')
DECLARED_TYPE = re.compile(r'\b(?:struct|enum|union|trait|type)\s+([A-Z]\w*)')
IMPORT = re.compile(r'\buse\s+([^;]+);')
RENAMED = re.compile(r'\b(\w+)\s+as\s+(\w+)\b')
STANDARD = {'alloc', 'any', 'array', 'char', 'cmp', 'convert', 'core', 'env', 'fmt', 'fs', 'hint', 'io', 'iter', 'mem',
            'panic', 'process', 'ptr', 'slice', 'std', 'str', 'sync', 'thread', 'time'}
PRIMITIVES = {'bool', 'c_char', 'c_int', 'c_uint', 'char', 'f32', 'f64', 'i8', 'i16', 'i32', 'i64', 'isize', 'str', 'u8',
              'u16', 'u32', 'u64', 'usize'}
NOT_CALLS = {'as', 'cfg', 'else', 'fn', 'for', 'if', 'in', 'let', 'loop', 'match', 'move', 'mut', 'ref', 'return',
             'unsafe', 'while'}
MUTABLE = ('borrow_mut', 'with_borrow_mut', 'take', 'replace', 'set')
C_PREPROCESSOR = re.compile(r'^[ \t]*#(?:.*\\\n)*.*$', re.M)


def registered(text):
    args = [text[m.end():find_balanced(text, m.end() - 1, '(', ')')] for m in REGISTRAR.finditer(text)]
    args += [m[1] or m[2] or '' for m in ASSIGNED.finditer(text)]
    return {name for arg in args for name in VALUE.findall(TURBOFISH.sub('', arg))}


def without_parameters(text):
    """A parameter handed on as `callback: name` is a value of the caller, not the function of that name."""
    for header in reversed(list(FN_HEADER_RE.finditer(text))):
        brace, end = _fn_body_span(text, header)
        if brace < 0:
            continue
        if names := re.findall(r'\b([a-z_]\w*)\s*:(?!:)', text[header.end() - 1:brace]):
            passed = rf'\b((?:func|callback)\s*[:=]\s*(?:Some\s*\(\s*)?)(?:{"|".join(names)})\b(?!\s*(?:\(|::|\.))'
            text = text[:brace] + re.sub(passed, r'\1()', text[brace:end]) + text[end:]
    return text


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


def arity(text, opened):
    """How many arguments, or parameters besides `self`, the parentheses that open at `opened` hold."""
    inside = text[opened + 1:find_balanced(text, opened, '(', ')')]
    inside = CLOSURE_HEAD.sub('', inside.replace('->', '  '))
    parts, depth, last = [], 0, 0
    for i, char in enumerate(inside):
        depth += {'(': 1, '[': 1, '{': 1, '<': 1, ')': -1, ']': -1, '}': -1, '>': -1}.get(char, 0)
        if char == ',' and depth <= 0:
            parts.append(inside[last:i])
            last = i + 1
    parts.append(inside[last:])
    return sum(1 for part in parts if part.strip() and not OWN_VALUE.fullmatch(part))


def entry_span(text, m):
    """The expression of a `fn name(..) => expr;` entry of a macro, which is the body that the macro writes."""
    opened = text.find('(', m.end() - 1)
    closed = find_balanced(text, opened, '(', ')')
    arrow = MACRO_ENTRY.match(text, closed + 1)
    if not arrow:
        return -1, -1
    depth = 0
    for i in range(arrow.end(), len(text)):
        depth += {'(': 1, '[': 1, '{': 1, ')': -1, ']': -1, '}': -1}.get(text[i], 0)
        if not depth and text[i] == ';':
            return arrow.end(), i
    return -1, -1


def standard_imports(text):
    """Names that a `use` takes from the standard library."""
    return {name for path in IMPORT.findall(text) if re.match(r'(?:::)?(?:core|std|alloc)\b', path)
            for name in re.findall(r'\b(\w+)\b(?!\s*::)', path)}


def imports(text):
    """The names that `use` brings in, and what a renamed one is called where it is declared."""
    paths = IMPORT.findall(text)
    return ({name for path in paths for name in re.findall(r'\b(\w+)\b(?!\s*::)', path)},
            {new: old for path in paths for old, new in RENAMED.findall(path) if new != '_'})


def state_closure(body, access, scope, cell):
    """What a `with_data` closure calls; a method of its value is written `@CELL.name`."""
    argument = body[access.end():find_balanced(body, access.end() - 1, '(', ')')]
    if value := PATH_VALUE.match(argument):
        return [value[1]]
    inner = Scope(None, scope.generics, '', '')
    inner.types = dict(scope.types)
    if param := STATE_PARAM.match(argument):
        inner.types[param[1]] = f'@{cell}'
    return calls_in(argument, inner)


def lent(header, body, access):
    """Whether `.borrow` is no cell's: one with arguments, or `Borrow::borrow` of a generic parameter."""
    obj, op = access.groups()
    if op in ('borrow', 'borrow_mut') and not re.compile(r'\s*\)').match(body, access.end()):
        return True
    kind = re.search(rf'\b{obj}\s*:\s*([A-Z]\w*)\b', header)
    return bool(kind and re.search(rf'\b{kind[1]}\s*:\s*(?:\w+::)*Borrow\b', header))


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
        return f'{self.types.get(found[1], "") if found else ""}.{m[1]}/{arity(text, m.end() - 1)}'


def calls_in(text, scope):
    """Called names; a method counts only when a trait of ours declares it."""
    text = re.sub(r'#\s*\[\s*cfg(?:_attr)?\b[^]]*\]', '', text)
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
    functions, declared, holds, closures, states = [], set(), [], [], []
    blocks, bodies = list(impl_blocks(text)), []
    for m in FN_HEADER_RE.finditer(text):
        start, end = entry_span(text, m)
        if start < 0:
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
        count = arity(text, text.index('(', m.end() - 1))
        bound = params | set(LOCAL_CLOSURE.findall(body))
        def part(names, begin, stop):
            nonlocal line
            accesses = []
            for access in ACCESS.finditer(body, begin, stop):
                line = line or line_index(text)
                obj, op = access.groups()
                cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(obj, obj)
                if (op not in ('take', 'replace', 'set') or cell in cells) and not lent(header, body, access):
                    accesses.append((line(start + access.start()), cell, op))
            calls = set(calls_in(body[begin:stop], scope)) - bound
            functions.append((m[1], names, m.start(), calls, accesses, owner, bare, count))

        for access in ACCESS.finditer(body):
            obj, op = access.groups()
            cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(obj, obj)
            borrows = op.endswith(('borrow', 'borrow_mut')) and not lent(header, body, access)
            if borrows or (op in ('take', 'replace', 'set') and cell in cells):
                line = line or line_index(text)
                span = borrowed_span(body, access) if 'borrow' in op else ''
                lends = any(re.search(rf'(?<![.\w]){name}\b', span) for name in params)
                if 'borrow' in op:
                    at = line(start + access.start())
                    spanned = sorted(set(calls_in(span, scope)) - bound)
                    holds.append((m.start(), at, cell, op in MUTABLE, spanned, lends))
        for access in STATE.finditer(body):
            line = line or line_index(text)
            cell = {v: k for k, v in LOCAL.findall(body[:access.start()])}.get(access[1], access[1])
            spanned = sorted(set(state_closure(body, access, scope, cell)) - bound)
            argument = body[access.end():find_balanced(body, access.end() - 1, '(', ')')]
            lends = any(re.search(rf'(?<![.\w]){name}\b', argument) for name in params)
            states.append((m.start(), line(start + access.start()), cell, spanned, lends))
        for name, at, argument in closure_arguments(body, scope):
            line = line or line_index(text)
            closures.append((m.start(), line(start + at), name, calls_in(argument, scope)))
        part({m[1], exported.get(m[1], m[1])}, 0, len(body))
        if re.search(r'_cb(?:_try)?$', m[1]) and 'match id' in body:
            arms = [*ARM.finditer(body)]
            for arm, after in zip(arms, [*arms[1:], None]):
                part({arm_name(m[1], arm[1])}, arm.end(), after.start() if after else len(body))
    facts = (states, dict(STATE_TYPE.findall(text)), standard_imports(text), set(DECLARED_TYPE.findall(text)),
             imports(text))
    return callbacks(NOT_PASSED.sub('', without_parameters(text))), functions, declared, trait_methods(text), facts, holds, closures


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


def visible_crates(root):
    """crate -> the crates of ours whose code it can name: itself and what it depends on, also through others."""
    needs = {p.parent.name: set(re.findall(r'(?m)^(sift-[\w-]+)\s*[.=]', p.read_text()))
             for p in (root / 'rust/crates').glob('*/Cargo.toml')}
    seen = {}
    for name in needs:
        seen[name], todo = {name}, [name]
        while todo:
            new = needs.get(todo.pop(), set()) - seen[name]
            seen[name] |= new
            todo += new
    return seen


class Calls:
    def __init__(self, rust, visible=None):
        self.visible = visible or {}
        self.declaring = defaultdict(set)
        for path, (_, _, _, traits, *_) in rust:
            for method in traits:
                self.declaring[method].add(crate(path))
        self.traits = set().union(*(traits for _, (_, _, _, traits, *_) in rust))
        self.by_name = defaultdict(list)
        self.typed = defaultdict(list)
        self.body = {}
        self.bare = set()
        self.arity = {}
        self.standard = {path: value[4][2] for path, value in rust}
        self.imported = {path: value[4][4][0] for path, value in rust}
        renames = defaultdict(dict)
        for path, value in rust:
            renames[crate(path)] |= value[4][4][1]
        self.renamed = {path: {new: old for new, old in renames[crate(path)].items() if new in value[4][4][0]}
                        for path, value in rust}
        for path, (_, functions, *_) in rust:
            for name, names, at, calls, accesses, owner, bare, count in functions:
                for alias in names:
                    key = path, at, alias
                    self.by_name[alias].append(key)
                    self.typed[owner, alias].append(key)
                    self.body[key] = name, calls, accesses
                    self.arity[key] = count
                    if bare:
                        self.bare.add(key)
        self.types = set().union(*(value[4][3] for _, value in rust)) | {owner for owner, _ in self.typed if owner}

    def typed_choices(self, qualifier, method):
        return qualifier and self.typed.get((qualifier, method))

    def plain(self, name):
        """The name as C declares it: a path that names no function of one of our types."""
        if '.' in name:
            return name.partition('/')[0]
        qualifier, _, method = name.rpartition('::')
        return name if self.typed_choices(qualifier, method) else method

    def targets(self, path, name):
        """Every function a call can run: all implementations for a trait method, else what the name resolves to."""
        name, _, count = name.partition('/')
        *qualifier, method = re.split(r'::|\.', name)
        qualifier = ''.join(qualifier)
        of_value = '.' in name or qualifier[:1].isupper() or qualifier == '?'
        if method == 'with_data' and '.' in name:
            return []
        if of_value and method in self.traits and distinctive(method) and self.sees(path, self.declaring[method]):
            return self.typed_choices(qualifier, method) or [
                k for k in self.by_name.get(method, []) if not count or self.arity[k] == int(count)]
        if '.' in name:
            return self.typed_choices(qualifier, method) or []
        return self.direct(path, name, anywhere=distinctive(method))

    @cache
    def direct(self, path, name, anywhere=False):
        """What a path call runs. A type of ours that defines the name decides; without one, the name alone does."""
        qualifier, _, method = name.rpartition('::')
        method = method if qualifier else self.renamed.get(path, {}).get(method, method)
        if choices := self.typed_choices(qualifier, method):
            return [k for k in choices if k[0] == path] or [k for k in choices if crate(k[0]) == crate(path)] or choices
        if qualifier[:1].isupper() and qualifier not in self.types | {'Self'}:
            return []
        choices = [k for k in self.by_name.get(method, ())
                   if method.startswith('sift_') or self.sees(path, {crate(k[0])})]
        if not qualifier or qualifier.islower():
            return self.in_scope(path, qualifier, method, [k for k in choices if k in self.bare], anywhere)
        near = [k for k in choices if k[0] == path] or [k for k in choices if crate(k[0]) == crate(path)]
        targets = near or (choices if anywhere or method.startswith('sift_') else [])
        return targets if len(targets) == 1 else []

    def sees(self, path, crates):
        """Whether code in `path` can name something of one of `crates`; without a crate graph, it can."""
        return crate(path) not in self.visible or not self.visible[crate(path)].isdisjoint(crates)

    def in_scope(self, path, module, method, free, anywhere):
        """The free functions that a bare or module path call can mean. A method is never among them."""
        if module:
            named = [k for k in free if re.search(rf'/{module}(?:/mod)?\.rs$', k[0])]
            if named or module in STANDARD:
                return [k for k in named if crate(k[0]) == crate(path)] or named
        elif method in self.standard.get(path, ()):
            return []
        near = [k for k in free if k[0] == path] or [k for k in free if crate(k[0]) == crate(path)]
        if near or method in self.imported.get(path, ()):
            return near or free
        return free if len(free) == 1 and (anywhere or method.startswith('sift_')) else []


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


def unseen(calls, quiet, path, name):
    """A call that cannot be followed to its end: a C function that a macro declares, or an unknown wrapper."""
    if '.' in name or calls.targets(path, name):
        return False
    qualifier, _, method = name.rpartition('::')
    if qualifier and method == 'default':
        return False
    if method in quiet or method in NOT_CALLS or qualifier in STANDARD | PRIMITIVES:
        return False
    return not qualifier[:1].isupper() and method not in calls.standard.get(path, ())


def entering(calls, reaches):
    """Functions that make a call for which `reaches(path, name)` holds, themselves or through others."""
    callers, todo = defaultdict(list), []
    for key, (_, names, _) in calls.body.items():
        if any(reaches(key[0], name) for name in names):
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


def held(rust, calls, rows, external, quiet):
    """Borrows of a cell that a callback borrows, alive over a call into PostgreSQL, and `StateCell` closures that
    make one."""
    inside = entering(calls, lambda path, name: calls.plain(name) in external)
    pg = lambda path, name: calls.plain(name) in external - quiet or unseen(calls, quiet, path, name)
    outside = entering(calls, pg)
    taken = {}
    for path, _, cell, op, _, root in rows:
        previous = taken.get((crate(path), cell), (root, False))
        taken[crate(path), cell] = previous[0], previous[1] or op in MUTABLE
    first = lambda path, names: next(
        (calls.plain(n) for n in names
         if calls.plain(n) in external or any(key in inside for key in calls.targets(path, n))), None)
    reaching = lambda path, names: next(
        (calls.plain(n) for n in names
         if pg(path, n) or any(key in outside for key in calls.targets(path, n))), None)
    names_at = {(path, at): name for path, (_, functions, *_) in rust for name, _, at, *_ in functions}
    found, lenders, stated = [], {}, set()
    types = {path: value[4][1] for path, value in rust}
    for path, value in rust:
        for at, line, cell, spanned, lends in value[4][0]:
            kind = types[path].get(cell) or next(
                (t[cell] for other, t in types.items() if cell in t and crate(other) == crate(path)), '')
            spanned = [n.replace(f'@{cell}.', f'{kind}.') for n in spanned]
            if lends:
                lenders[path, at] = cell
                stated.add((path, at))
            if into := reaching(path, spanned):
                found.append((path, line, cell, 'closure', names_at[path, at], into))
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
            if not lender:
                continue
            cell = lenders[lender[:2]]
            if lender[:2] in stated:
                if into := reaching(path, spanned):
                    found.append((path, line, cell, 'closure', names_at[path, at], into))
            elif into := first(path, spanned):
                root = taken[crate(lender[0]), cell][0]
                found.append((path, line, cell, 'held', names_at[path, at], f'{into}, borrowed by {root}'))
    return found


def read_reads(root):
    """C functions that only read, each with the reason."""
    path = root / READS
    rows = [line.split('\t', 1) for line in (path.read_text().splitlines() if path.exists() else []) if line]
    if bare := [row[0] for row in rows if len(row) < 2 or not row[1].strip()]:
        sys.exit(f'{READS}: no reason for {", ".join(bare)}')
    return frozenset(row[0] for row in rows)


def analyze(results, quiet=frozenset(), reads=frozenset(), visible=None, texts=None):
    rust = [(path, value) for path, value in results if path.endswith('.rs')]
    roots = c_roots(value for path, value in results if not path.endswith('.rs'))
    for _, (names, *_) in rust:
        roots |= names
    calls = Calls(rust, visible)
    rows = reachable(calls, roots)
    declared = set().union(*(declared for _, (_, _, declared, *_) in rust))
    external = declared - calls.by_name.keys() - calls.traits - quiet
    found = rows + held(rust, calls, rows, external, quiet | reads)
    return found + (field_rows(texts, roots) if texts else [])


CAST = re.compile(r'\bcast\s*::\s*<\s*(?:[\w:]+\s*::\s*)?(\w+)')
FIELD = re.compile(r'\b(\w+)\s*:\s*(?:\w+::)*(?:RefCell|StateCell)\s*<')
STRUCT = re.compile(r'\bstruct\s+(\w+)\b[^{]*\{')
FIELD_ACCESS = re.compile(r'\.\s*(\w+)\s*\.\s*((?:with_)?borrow(?:_mut)?|take|replace|set|with_data)\s*\(')


def struct_cells(text):
    """Type -> the RefCell and StateCell fields declared on it."""
    found = {}
    for m in STRUCT.finditer(text):
        body = text[m.end() - 1:find_balanced(text, m.end() - 1)]
        fields = set(FIELD.findall(body))
        if fields:
            found[m[1]] = fields
    return found


def field_rows(texts, roots):
    """Callback accesses of a RefCell or StateCell field of the type its argument is cast to."""
    types = {}
    stripped = {}
    for path, raw in texts:
        if not path.endswith('.rs'):
            continue
        stripped[path] = strip_cfg_test(strip_rs(raw))
        types.update(struct_cells(stripped[path]))
    rows = []
    reached = set()
    for path, text in stripped.items():
        for m in FN_HEADER_RE.finditer(text):
            start, end = _fn_body_span(text, m)
            if start < 0 or (m[1] not in roots and not CLEANUP.fullmatch(m[1])):
                continue
            reached.update(name for name in CAST.findall(text[start:end]) if name in types)
    field_names = set().union(*(types[name] for name in reached)) if reached else set()
    for path, text in stripped.items():
        line = line_index(text)
        for m in FN_HEADER_RE.finditer(text):
            start, end = _fn_body_span(text, m)
            if start < 0 or (m[1] not in roots and not CLEANUP.fullmatch(m[1])):
                continue
            body = text[start:end]
            fields = set().union(*(types.get(name, ()) for name in CAST.findall(body)))
            for access in FIELD_ACCESS.finditer(body):
                # take and replace are the cleanup: the scan moves the state out, so the callback finds the cell free.
                if access[1] in fields and access[2] not in ('take', 'replace'):
                    rows.append((path, line(start + access.start()), access[1], access[2], m[1], m[1]))
        # a field a callback reaches must not stay borrowed over a call
        for m in FN_HEADER_RE.finditer(text):
            start, end = _fn_body_span(text, m)
            if start < 0:
                continue
            body = text[start:end]
            for access in FIELD_ACCESS.finditer(body):
                if access[1] not in field_names or access[2] in ('take', 'replace', 'set'):
                    continue
                span = body[access.end():]
                if CALL.search(span.split(';', 1)[0] + span[:200]):
                    rows.append((path, line(start + access.start()), access[1], 'held', m[1], m[1]))
    return rows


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
    texts = [(p, path.read_text()) for p, path in files]
    return analyze(list(zip((p for p, _ in files), results)), quiet_calls(root), read_reads(root), visible_crates(root), texts)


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
    new = found - Counter({entry: count for entry, (count, _) in known.items() if not entry.endswith('\tclosure')})
    for path, line, cell, op, name, root in rows:
        if key((path, line, cell, op, name, root)) in new:
            what = f'{cell} in {name} is {HELD} (first call: {root})' if op == 'held' else \
                f'{cell} in {name}: {root} is {CLOSURE}' if op == 'closure' else \
                f'{cell}.{op}() in {name}, reached from callback {root}: {MESSAGE}'
            print(f'{path}:{line}: {what}')
    unexplained = sorted(e for e in found.keys() & known.keys() if e.endswith('\theld') and not known[e][1])
    for entry in unexplained:
        print(f'{BASELINE}: {entry}: {UNEXPLAINED}')
    print(f'rust-exit-borrow: {sum(new.values())} new, {len(unexplained)} without a reason, {sum(found.values())} total')
    return int(bool(new or unexplained))


def selftest_rows(files, **options):
    rows = [(f'rust/crates/{path}', source) for path, source in files.items()]
    return analyze([(path, scan(path, source.encode())) for path, source in rows], texts=rows, **options)


def selftest_states():
    source = '''
thread_local! { static SHARED: StateCell<Shared> = const { StateCell::new(Shared) }; }
struct Shared;
impl Shared { fn refresh(&mut self) { self.ask() } fn ask(&mut self) { elog() } fn count(&mut self) {} }
struct Far; struct Near;
trait Keyed { fn same_key(&self, k: u32); }
trait Plain { fn same_key(&mut self); }
impl Keyed for Near { fn same_key(&self, k: u32) {} }
impl Plain for Far { fn same_key(&mut self) { elog() } }
extern "C" { fn elog(); }
host_fns! { fn entry() => elog(); }
fn direct_call() { SHARED.with_data(|s| elog()); }
fn through_method() { SHARED.with_data(|s| s.refresh()); }
fn through_entry() { SHARED.with_data(|s| entry()); }
fn macro_declared() { SHARED.with_data(|s| declared_by_a_macro()); }
fn only_value() { SHARED.with_data(|s| { s.count(); core::mem::take(s); NonNull::new(s) }); }
fn conditional() { SHARED.with_data(|s| { #[cfg(not(any(test, feature = "debug")))] s.count(); }); }
fn other_arity(e: E) { SHARED.with_data(|s| e.same_key(1)); }
fn same_arity(e: E) { SHARED.with_data(|s| e.same_key()); }
fn lend_state<R>(f: impl FnOnce(&mut Shared) -> R) -> R { SHARED.with_data(|s| f(s)) }
fn lends_pg() { lend_state(|s| elog()); }
fn lends_value() { lend_state(|s| s.count()); }
'''
    rows = selftest_rows({'sift-pg-x/src/s.rs': source})
    assert sorted(name for _, _, _, op, name, _ in rows if op == 'closure') == [
        'direct_call', 'lends_pg', 'macro_declared', 'same_arity', 'through_entry', 'through_method'], sorted(rows)
    assert len(rows) == 6, sorted(rows)
    downstream = {'sift-pg-y/src/d.rs': 'trait Away { fn far_away(&self); } impl Away for D { fn far_away(&self) { x() } }',
                  'sift-pg-x/src/s.rs': 'fn asks(e: E) { SHARED.with_data(|s| e.far_away()); } extern "C" { fn x(); }'}
    assert not selftest_rows(downstream, visible={'sift-pg-x': {'sift-pg-x'}, 'sift-pg-y': {'sift-pg-x', 'sift-pg-y'}})
    assert selftest_rows(downstream)


def selftest_resolution():
    callers = '''
struct Pool;
impl Pool { fn wipe_all(&self) {} fn new() { STATE.with(|c| c.borrow_mut()); } }
fn arm(cx: Cx) { cx.on_reset(resolving_xact, null()); }
fn resolving_xact(out: &mut Sink, owner: Rows) { wipe_all(); core::mem::take(owner); NonNull::new(owner); out.borrow(1); }
fn lent_xact<R: Borrow<u32>>(owner: R) { owner.borrow(); }
fn arm_lent(cx: Cx) { cx.on_reset(lent_xact, null()); }
'''
    callees = '''
fn wipe_all() { STATE.with(|c| c.borrow_mut()); }
fn take(value: u32) { STATE.with(|c| c.borrow_mut()); }
'''
    rows = selftest_rows({'sift-pg-x/src/a.rs': callers, 'sift-pg-x/src/b.rs': callees})
    assert sorted(name for _, _, _, _, name, _ in rows) == ['wipe_all'], sorted(rows)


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
fn hand_on(verify: Hook) { let v = Verifier { callback: verify }; }
fn verify() { STATE.with(|c| c.borrow_mut()); }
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
                    ('postgres/a.c', scan('a.c', c.encode()))],
                   texts=[('rust/crates/sift-pg-x/src/a.rs', rust), ('postgres/a.c', c)])
    assert sorted((name, op) for _, _, _, op, name, _ in rows if op != 'held') == [
        ('at_end', 'with_borrow'), ('cached_gone', 'set'), ('clear', 'borrow_mut'), ('only_here', 'borrow_mut'),
        ('renamed_release', 'replace'), ('shut', 'borrow_mut'), ('sift_from_c', 'take'),
        ('sift_rs_x_cb_try', 'borrow')], sorted(rows)
    assert sorted(name for _, _, _, op, name, _ in rows if op == 'held') == [
        'guard_over_pg', 'holds_dyn', 'holds_loud', 'holds_over_pg', 'holds_rebound', 'lends_over_pg',
        'scrutinee'], sorted(rows)
    selftest_states()
    selftest_resolution()
    box = 'struct F1ScanRsBox { state: RefCell<Option<u32>>, generation: u32 }\n'
    drop = '''
unsafe extern "C" fn scan_rs_drop_cb(box_ptr: *mut c_void) {
    if let Some(bx) = box_ptr.cast::<F1ScanRsBox>().as_ref() { let _ = bx.state.borrow_mut(); }
}
fn scan_next(bx: &F1ScanRsBox) { let mut state = bx.state.borrow_mut(); elog(); }
fn arm(cx: Cx) { cx.on_reset(scan_rs_drop_cb, null()); }
extern "C" { fn elog(); }
'''
    field_found = analyze([('rust/crates/sift-pg-x/src/scan_box.rs', scan('scan_box.rs', box.encode())),
                           ('rust/crates/sift-pg-x/src/scan.rs', scan('scan.rs', drop.encode()))],
                          texts=[('rust/crates/sift-pg-x/src/scan_box.rs', box),
                                 ('rust/crates/sift-pg-x/src/scan.rs', drop)])
    assert ('state', 'borrow_mut', 'scan_rs_drop_cb') in [(cell, op, name) for _, _, cell, op, name, _ in field_found], field_found
    assert ('state', 'held', 'scan_next') in [(cell, op, name) for _, _, cell, op, name, _ in field_found], field_found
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
