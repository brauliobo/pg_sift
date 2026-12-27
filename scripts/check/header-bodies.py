#!/usr/bin/env python3
"""Function bodies live in .c compilation units, not in headers.

A header of src/ declares; the only bodies it may hold are static inline functions (the specifier spelled out or through a macro that expands to
static and inline) and macros. A body anywhere else in a header (a plain or static function, or one named by a macro such as KFN(x)) is a .c file
hidden from the build lists and the file-size limit. A header whose bodies (static inline ones too) only one .c file reaches, directly or through
other headers, is the same thing: that code belongs to that .c, or to a .c of its own. A file of src/ that includes a .c file is the same again.
Includers are counted over the whole tree (src/, test/, tools/, sqlite/, mariadb/), so a header shared by a backend test and a unit test is shared.
The fix is a real .c compilation unit with the declarations in a header: add it to the lists the other splits touch (src/pg-only.list or a portable
list, test/mem/owners.tsv, scripts/ci/moved-sources.tsv), or put the bodies back into the one .c that uses them when it stays under the size limit.
Renaming the header, wrapping a body in static inline or in a macro is not the fix.
scripts/check/header-bodies.allow names the headers that compile one body under several targets (a SIMD level per includer, with its target options)
and the ones still waiting for their split, each with a reason; a line whose header no longer breaks the rule fails, so the list only shrinks.

  scripts/check/header-bodies.py             exit 1 on a body in a header, a header with bodies only one .c reaches, a src/ file that includes a .c
  scripts/check/header-bodies.py --selftest
"""
import collections
import os
import posixpath
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOW = 'scripts/check/header-bodies.allow'
INCLUDE_ROOTS = ('', 'src', 'test/unit', 'sqlite', 'mariadb')
INCLUDE = re.compile(r'^[ \t]*#[ \t]*include[ \t]+"([^"]+)"', re.M)
DEFINE = re.compile(r'^[ \t]*#[ \t]*define[ \t]+(\w+)[ \t]+((?:[^\n]*\\\n)*[^\n]*)', re.M)
INLINE = {'inline', '__inline', '__inline__', 'pg_attribute_always_inline'}
MACRO_CALL = re.compile(r'^\w+\s*\(.*\)\s*$')
FIX = ('split the code into a real .c compilation unit with the declarations in a header (src/pg-only.list or a portable list, test/mem/owners.tsv, '
       'scripts/ci/moved-sources.tsv), or put the bodies back into the one .c that uses them; renaming the header or wrapping a body in static inline or a macro is not the fix')


def blank(m):
    return re.sub(r'[^\n]', ' ', m.group(0))


def strip(src):
    """The text with comments, literals and preprocessor lines blanked, line numbers kept."""
    src = re.sub(r'/\*.*?\*/|//[^\n]*|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'', lambda m: blank(m) if m.group(0)[0] == '/' else m.group(0)[0] * 2 + blank(m)[2:], src, flags=re.S)
    return re.sub(r'^[ \t]*#(?:[^\n]*\\\n)*[^\n]*', blank, src, flags=re.M)


def inline_macros(texts):
    """The object-like macros whose expansion holds static and inline (SIFT_INLINE, NK)."""
    out = set()
    for t in texts.values():
        for name, body in DEFINE.findall(t):
            words = set(re.findall(r'\w+', body))
            if 'static' in words and (words & INLINE or 'always_inline' in words):
                out.add(name)
    return out


def params_open(head):
    """The offset of the ( of the last balanced group of head (the parameter list of a definition)."""
    depth = 0
    for i in range(len(head) - 1, -1, -1):
        depth += head[i] == ')'
        depth -= head[i] == '('
        if head[i] == '(' and depth == 0:
            return i
    return -1


def definitions(text, macros):
    """(line, name, static inline) of each function definition at file scope."""
    s = strip(text)
    depth, start = 0, 0
    for i, ch in enumerate(s):
        if ch == '{' and depth == 0:
            head = s[start:i].rstrip()
            p = params_open(head) if head.endswith(')') else -1
            pre = head[:p]
            if p > 0 and '=' not in pre and not re.search(r'\b(struct|union|enum)\b[\s\w]*$', pre):
                lines = pre.split('\n')
                # a file-scope macro call (SIFT_DEFINE_CMP(...)) on a line of its own before the definition ends the statement
                for k in range(len(lines) - 2, -1, -1):
                    if MACRO_CALL.match(lines[k]) and lines[k].count('(') == lines[k].count(')'):
                        lines = lines[k + 1:]
                        break
                spec = '\n'.join(lines)
                name = re.search(r'(\w+\s*(?:\([^()]*\))?)\s*$', spec)
                words = set(re.findall(r'\w+', spec))
                yield s.count('\n', 0, start + p) + 1, re.sub(r'\s+', '', name.group(1)) if name else '?', bool(words & macros) or ('static' in words and bool(words & INLINE))
            depth = 1
        elif ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
            if depth == 0:
                start = i + 1
        elif ch == ';' and depth == 0:
            start = i + 1


def resolve(includer, name, files):
    for base in (posixpath.dirname(includer),) + INCLUDE_ROOTS:
        p = posixpath.normpath(posixpath.join(base, name))
        if p in files:
            return p
    return None


def findings(texts, allow):
    """The messages for the tree texts (path: content); allow maps a header to its reason."""
    macros = inline_macros(texts)
    includers = collections.defaultdict(set)
    out = []
    for f, t in texts.items():
        for name in INCLUDE.findall(t):
            p = resolve(f, name, texts)
            if p:
                includers[p].add(f)
                if f.startswith(('src/', 'include/', 'postgres/')) and p.endswith('.c'):
                    out.append('%s: includes %s: a .c file is a compilation unit of its own; %s' % (f, p, FIX))

    def units(h, seen):
        got = set()
        for f in includers[h] - seen:
            seen.add(f)
            got |= {f} if f.endswith('.c') else units(f, seen)
        return got

    broken = set()
    for f in sorted(texts):
        if not (f.startswith(('src/', 'include/', 'postgres/')) and f.endswith('.h')):
            continue
        defs = list(definitions(texts[f], macros))
        bad = [d for d in defs if not d[2]]
        reached = units(f, {f}) if defs else set()
        msgs = ['%s:%d: %s has a body in a header and is not static inline: %s' % (f, line, name, FIX) for line, name, _ in bad]
        if defs and len(reached) == 1:
            msgs.append('%s: holds %d function bodies and only %s includes it: it is part of that file, not a shared header; %s' % (f, len(defs), next(iter(reached)), FIX))
        if msgs:
            broken.add(f)
            if f not in allow:
                out += msgs
    out += ['%s: %s is in the list but holds no body the rule rejects: remove the line' % (ALLOW, f) for f in sorted(set(allow) - broken)]
    return out


def read_allow(text):
    allow = {}
    for n, line in enumerate(text.split('\n'), 1):
        if line.strip() and not line.startswith('#'):
            f = line.split('\t')
            if len(f) != 2 or not f[1].strip():
                raise SystemExit('%s:%d: a line is a header and a reason, tab separated' % (ALLOW, n))
            allow[f[0]] = f[1]
    return allow


def selftest():
    c = {'src/a/x.c': '#include "a/x.h"\n', 'src/a/y.c': '#include "a/x.h"\n'}
    plain = dict(c, **{'src/a/x.h': '/* x */\nint\nx_sum(int a, int b)\n{\n\treturn a + b;\n}\n'})
    inline = dict(c, **{'src/a/x.h': 'static inline int\nx_sum(int a, int b)\n{\n\treturn a + b;\n}\n'})
    got = findings(plain, {})
    assert len(got) == 1 and got[0].startswith('src/a/x.h:3: x_sum has a body') and 'real .c compilation unit' in got[0], got
    assert not findings(inline, {}), findings(inline, {})
    cases = [  # header text, the names flagged as bodies that are not static inline
        ('static int\nx_one(void)\n{\n\treturn 1;\n}\n', ['x_one']),
        ('static __attribute__((cold, noreturn)) inline void\nx_die(void)\n{\n\tabort();\n}\n', []),
        ('#define XI static inline __attribute__((always_inline))\nXI int x_one(void) { return 1; }\n', []),
        ('#define X_CMP(n, t) \\\nstatic inline int \\\nn(const void *a, const void *b) \\\n{ \\\n\treturn 0; \\\n}\nX_CMP(x_cmp_i32, int)\nX_CMP(x_cmp_i64, long)\n'
         'static inline int\nx_two(void)\n{\n\treturn 2;\n}\n', []),
        ('X_HEAP(x_heap, int)\nvoid\nKFN(popcount)(const char *p)\n{\n}\n', ['KFN(popcount)']),
        ('typedef struct X { int a; } X;\nstatic const X x_zero = {0};\nstruct Y\n{\n\tint b;\n};\nenum { X_A, X_B };\nint x_decl(void);\n', []),
        ('static inline int\nx_brace(void)\n{\n\tconst char *s = "{";\n\treturn s[0] == \'}\';\n}\n', []),
    ]
    for text, want in cases:
        got = [n for _, n, ok in definitions(text, inline_macros({'h': text})) if not ok]
        assert got == want, (text, got, want)
    one = {'src/a/x.c': '#include "a/x.h"\n', 'src/a/x.h': inline['src/a/x.h']}
    got = findings(one, {})
    assert len(got) == 1 and 'only src/a/x.c includes it' in got[0], got
    via = dict(one, **{'src/a/x.c': '#include "a/int.h"\n', 'src/a/int.h': '#include "a/x.h"\n'})
    assert len(findings(via, {})) == 1, 'a header reached through another header is still single-unit'
    shared = dict(one, **{'test/unit/a/x.c': '#include "a/x.h"\n'})
    assert not findings(shared, {}), 'a header a unit test includes too is shared'
    decl = {'src/a/x.c': '#include "a/x.h"\n', 'src/a/x.h': 'int x_sum(int a, int b);\n#define X_TWICE(a) ((a) * 2)\n'}
    assert not findings(decl, {}), 'declarations and macros in a single-unit header are fine'
    inc = {'src/a/x.c': '#include "a/y.c"\n', 'src/a/y.c': 'int y(void) { return 0; }\n'}
    assert len(findings(inc, {})) == 1, 'a src/ file that includes a .c passed'
    assert not findings(plain, {'src/a/x.h': 'one body, one target per includer'})
    assert findings(inline, {'src/a/x.h': 'stale'}) == [ALLOW + ': src/a/x.h is in the list but holds no body the rule rejects: remove the line']
    print('header-bodies: selftest ok')


def main():
    if '--selftest' in sys.argv:
        return selftest()
    os.chdir(ROOT)
    files = subprocess.run(['git', 'ls-files', '--', '*.c', '*.h', '*.inc'], capture_output=True, text=True, check=True).stdout.split()
    texts = {f: open(f, errors='replace').read() for f in files}
    out = findings(texts, read_allow(open(ALLOW).read()))
    for m in out:
        print(m)
    if out:
        return 1
    print('header-bodies: ok, %d headers' % sum(f.startswith(('src/', 'include/', 'postgres/')) and f.endswith('.h') for f in files))


sys.exit(main())
