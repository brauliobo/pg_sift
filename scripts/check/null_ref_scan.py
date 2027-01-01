"""For rust-null-ref: the functions, calls, bindings and host tables of one Rust or C file."""
import re

from null_ref_body import Body, Source, calls, sinks, C_KEYWORDS
from rust_src import File, OPEN


def summarize(src, name, params, a, b, test):
    body = Body(src, name, params, a, b)
    found = []
    for callee, qualifier, how, args, at in calls(body):
        passed = [body.nullness(x, y, at) for x, y in args]
        texts = [src.text(x, y)[:60] if kind is not None else '' for (x, y), (kind, _) in zip(args, passed)]
        known = [body.literal(x, y) for x, y in args]
        whole = [body.param_of(x, y, at) if value is None else None for (x, y), value in zip(args, known)]
        found.append((callee, qualifier, how, passed, src.line(at), texts, body.needs(at), known, whole))
    refs = [(n, src.line(i), f'{params[n][0]} > {text}', body.needs(i)) for n, i, text in sinks(body)]
    return {'name': name, 'params': [p[0] for p in params], 'calls': found, 'sinks': refs, 'line': src.line(a),
            'test': test, 'c': src.c}


def macro_fns(src, ranges):
    """(name token, parameter list, body range) of functions a macro declares as `name(a: T) -> R => body;`."""
    s, match = src.s, src.f.match
    for low, high in ranges:
        i = low + 1
        while i < high:
            if not (s[i] == '(' and src.ident(i - 1) and s[i - 2] not in ('!', '.', ':') and i in match):
                i += 1
                continue
            params = src.f.split(i + 1, match[i])
            if not all(s[x:y][1:2] == [':'] or s[x:y][2:3] == [':'] for x, y in params):
                i += 1
                continue
            k = match[i] + 1
            while k < high and not (s[k] == '=' and s[k + 1] == '>') and s[k] not in (';', '{'):
                k = match[k] + 1 if s[k] in '([' and k in match else k + 1
            if not (k < high and s[k] == '='):
                i += 1
                continue
            start = k + 2
            if s[i - 2] == 'fn' and s[start] == '{':
                i += 1
                continue
            e = start
            while e < high and s[e] != ';':
                e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
            if '$' not in s[i:e]:
                yield i - 1, params, (start - 1, e)
            i = e


def closure_fields(src):
    """(field token, parameter names, body range) of `field: |a, b| body` in a struct literal."""
    s, match = src.s, src.f.match
    for i in range(2, len(s) - 3):
        lone = s[i] == ':' and s[i - 1] != ':' and s[i + 1] != ':'
        if not (lone and src.ident(i - 1) and s[i - 2] in ('{', ',', ']')):
            continue
        k = i + 1
        if s[k] == '|':
            end = next((j for j in range(k + 1, min(k + 60, len(s))) if s[j] == '|'), None)
            if end is None:
                continue
            names = [s[x] if s[x] != 'mut' else s[x + 1] for x, y in src.f.split(k + 1, end) if x < y]
            e = end + 1
            while e < len(s) and s[e] not in (',', '}'):
                e = match[e] + 1 if s[e] in OPEN and e in match else e + 1
            yield i - 1, names, (end, e)


def rust_params(src, x, aliases):
    s, out = src.s, []
    for name, a, b in x:
        raw = s[a] == '*' or any(w in aliases for w in s[a:b])
        out.append((name, raw and s[a] != '&', s[a:a + 2] == ['Option', '<']))
    return out


def test_ranges(src):
    """Token ranges of `#[cfg(test)]` modules and of `#[test]` functions."""
    s, match, out = src.s, src.f.match, []
    for i, x in enumerate(s):
        if x != '#' or s[i + 1:i + 2] != ['['] or i + 1 not in match:
            continue
        words = s[i + 2:match[i + 1]]
        if words[:1] == ['test'] or words[:2] == ['cfg', '('] and 'test' in words and 'not' not in words:
            k = match[i + 1] + 1
            while k < len(s) and s[k] not in ('{', ';'):
                k = match[k] + 1 if s[k] in '([' and k in match else k + 1
            if k < len(s) and s[k] == '{' and k in match:
                out.append((i, match[k]))
    return out


def impl_types(src):
    """(type, first token, last token) of every `impl` block."""
    s, match = src.s, src.f.match
    for i, x in enumerate(s):
        if x != 'impl' or i and s[i - 1] not in ('}', ';', '{', ']', 'unsafe', 'pub', ')'):
            continue
        j, angle, words = i + 1, 0, []
        while j < len(s) and s[j] not in ('{', ';'):
            if s[j] == '<':
                angle += 1
            elif s[j] == '>' and s[j - 1] != '-':
                angle -= 1
            elif angle == 0 and s[j] == 'for':
                words = []
            elif angle == 0 and s[j] == 'where':
                while s[j + 1] not in ('{', ';'):
                    j += 1
            elif angle == 0 and src.ident(j):
                words.append(s[j])
            j += 1
        if s[j:j + 1] == ['{'] and words and j in match:
            yield words[-1], j, match[j]


def scan_rust(path, raw):
    """What one Rust file says; nothing here depends on another file."""
    src = Source(File(path, raw.decode()), False)
    s, f = src.s, src.f
    tests = test_ranges(src)
    is_test = lambda i: any(a <= i <= b for a, b in tests)
    aliases = {s[i + 1] for i, x in enumerate(s) if x == 'type' and s[i + 2:i + 4] == ['=', '*']}
    fns, owners = [], list(impl_types(src))
    for x in f.fns:
        if is_test(x.body[0]):
            continue
        params = rust_params(src, x.params, aliases)
        owner = next((kind for kind, a, b in reversed(owners) if a < x.body[0] < b), None)
        fns.append(summarize(src, x.name, params, *x.body, False) | {'owner': owner})
    for i, params, body in macro_fns(src, f.macro_ranges()):
        if is_test(i):
            continue
        listed = []
        for a, b in params:
            colon = a + 1 if s[a + 1] == ':' else a + 2
            listed.append((s[colon - 1], colon + 1, b))
        fns.append(summarize(src, s[i], rust_params(src, listed, aliases), *body, False))
    for i, params, body in closure_fields(src):
        if not is_test(i):
            fns.append(summarize(src, s[i], [(p, False) for p in params], *body, False))
    binds, renames, tables = [], {}, {}
    for i, x in enumerate(s):
        if x == 'as' and src.ident(i - 1) and src.ident(i + 1) and s[i + 2:i + 3] in ([';'], [','], ['}']):
            renames[s[i + 1]] = s[i - 1]
        elif x == ':' and s[i - 1] != ':' and s[i + 1] != ':' and src.ident(i - 1):
            k = i + 3 if s[i + 1] == 'Some' and s[i + 2] == '(' else i + 1
            j = k
            while src.ident(j) and s[j + 1:j + 3] == [':', ':']:
                j += 3
            if src.ident(j) and s[j + 1:j + 2] and s[j + 1] in (',', '}', ')', 'as'):
                binds.append((s[i - 1], s[j], s[j - 3] if j > k else None))
        elif x == 'FnTable' and s[i + 1:i + 3] == ['(', '[']:
            start = next((k for k in range(i - 1, max(i - 30, 0), -1) if s[k] == 'static'), None)
            if start is not None:
                entries = []
                for a, b in f.split(i + 3, f.match[i + 2]):
                    j = a
                    while src.ident(j) and s[j + 1:j + 3] == [':', ':']:
                        j += 3
                    entries.append((s[j], s[j - 3] if j > a else None))
                tables[s[start + 1]] = entries
    consts = [(s[i + 1], s[j + 1]) for i, x in enumerate(s) if x == 'const' and src.ident(i + 1)
              for j in [next((k for k in range(i + 2, min(i + 12, len(s) - 2)) if s[k] == '='), None)]
              if j and f.t[j + 1][0] == 'num' and s[j + 2] == ';']
    return {'path': path, 'fns': fns, 'binds': binds, 'renames': renames, 'tables': tables, 'slots': {},
            'consts': consts}


DEFINE = re.compile(r'^[ \t]*#[ \t]*define[ \t]+(\w+)[ \t]+\(\(.*\(\s*\*\s*\).*\)\s*(\w+)\[(\d+)\]\)\s*$', re.M)
PREPROCESSOR = re.compile(r'^[ \t]*#(?:[^\n]*\\\n)*[^\n]*', re.M)


def scan_c(path, raw):
    """What one C file says."""
    text = raw.decode(errors='replace')
    slots = {m[1]: (m[2], int(m[3])) for m in DEFINE.finditer(text)}
    blank = PREPROCESSOR.sub(lambda m: '\n' * m[0].count('\n'), text)
    src = Source(File(path, blank), True)
    s, f = src.s, src.f
    fns, binds, i = [], [], 0
    while i < len(s):
        if s[i] == '=' and src.ident(i - 1) and (s[i - 2] == '.' or s[i - 3:i - 1] == ['-', '>']):
            j = i + 1
            if src.ident(j) and s[j + 1:j + 2] and s[j + 1] in (',', '}', ';', ')'):
                binds.append((s[i - 1], s[j], None))
        i += 1
    i = 0
    while i < len(s):
        if s[i] == '{' and i in f.match:
            k = i - 1
            while k > 0 and (s[k] == ')' and k in f.match and src.ident(f.match[k] - 1)
                             and s[f.match[k] - 1] in ('pg_attribute_unused', '__attribute__', 'pg_noreturn')):
                k = f.match[k] - 2
            if s[k] == ')' and k in f.match and src.ident(f.match[k] - 1) and s[f.match[k] - 1] not in C_KEYWORDS:
                open_at = f.match[k]
                params = []
                for a, b in f.split(open_at + 1, k):
                    words = [n for n in range(a, b) if src.ident(n) and s[n] not in ('pg_attribute_unused', 'void')]
                    if words:
                        params.append((s[words[-1]], False))
                if s[open_at + 1:k] == ['PG_FUNCTION_ARGS']:
                    params = [('fcinfo', False)]
                fns.append(summarize(src, s[open_at - 1], params, i, f.match[i], '/test/' in path))
                i = f.match[i]
        i += 1
    consts = re.findall(r'^[ \t]*#[ \t]*define[ \t]+([A-Z]\w+)[ \t]+(\d+)[uUlL]*[ \t]*$', text, re.M)
    return {'path': path, 'fns': fns, 'binds': binds, 'renames': {}, 'tables': {}, 'slots': slots, 'consts': consts}
