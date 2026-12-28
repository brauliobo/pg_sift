#!/usr/bin/env python3
"""Dead code of src/ and of test/unit: a function, a file-scope variable or constant, a type, a macro or an enum value that nothing uses, a header nothing includes, and a .c file
that nothing builds.
A use is any mention outside the definition: a call, a callback stored in an ops or routine table, a hook assignment, a macro body, a string (dlsym, a C name a TAP test
hands to gdb), the C name of a SQL function in a .sql or .spec file (AS 'MODULE_PATHNAME', 'name'), and the unit tests, which include .c files and so reach their static
functions. The scan reads the sources, not one build, so every flavor counts at once (release, SIFT_TESTING, Vulkan, NEON, AVX). Code under #if 0 is no use, and neither
is a use from dead code: a function only a dead function or a dead ops table names is dead too (the scan runs to a fixed point). A static function, variable or macro of a
.c file is used only by that file and the files that include it. The library builds the .c files the OBJS wildcard of the Makefile matches; the SQLite and MariaDB hosts
and the unit tests build theirs by #include. scripts/check/dead-code.allow names the entry points nothing in the tree names: the ones the server or the loader calls by a
fixed symbol. A setting's registration (DefineCustom*Variable, or a {"sift.name", .., &variable} row of a table of settings) binds its variable without reading
it: a setting whose variable nothing else reads is dead, unless its registration names a hook function.
  scripts/check/dead-code.py             the findings, exit 1 if any
  scripts/check/dead-code.py --selftest
"""
import glob, os, posixpath, re, subprocess, sys

JUDGED = ('src/', 'include/', 'postgres/', 'test/unit/')
C_FILES = ('.c', '.h', '.inc')
SCRIPTS = ('.sh', '.bash', '.pl', '.pm', '.py', '.gdb', '.rs')
SQL = ('.sql', '.spec')
MAKE = ('.mk',)
# a copy of the declarations of an outside API: its enum ranges and types follow the API (the Vulkan subset of agg/vk), not the uses here
USE_DIRS = ('src', 'include', 'postgres', 'shaders', 'rust', 'test', 'sqlite', 'mariadb', 'sql', 'tools', 'fuzz', 'bench', 'Makefile')
INCLUDE_ROOTS = ('', 'src', 'include', 'postgres/include', 'shaders', 'test/unit', 'sqlite', 'mariadb')

COMMENT = re.compile(r'/\*.*?\*/|//[^\n]*|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'', re.S)
TOKEN = re.compile(r'"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'|[A-Za-z_]\w*|\d\w*|->|[{}()\[\];=,*.&]|\n')
REGISTER = re.compile(r'DefineCustom\w+Variable')
IDENT = re.compile(r'[A-Za-z_]\w*')
C_NAME = re.compile(r"\bAS\s+'[^']*'\s*,\s*'(\w+)'", re.I)
NOT_TYPE = frozenset('return sizeof if while for switch case goto else do struct union enum'.split())
STORAGE = frozenset(['static', 'extern', 'typedef'])
KEYWORDS = frozenset('''auto bool char const double float inline int long register restrict short signed unsigned void volatile _Bool _Atomic __attribute__
    __restrict __inline__ __extension__ return sizeof if while for switch case goto else do struct union enum static extern typedef'''.split())


def blank_comments(text):
    """Comments become spaces (the newlines stay, so do the line numbers); string literals stay: a C name in a string is a use."""
    return COMMENT.sub(lambda m: m.group(0) if m.group(0)[0] in '"\'' else re.sub(r'[^\n]', ' ', m.group(0)), text)


class CFile:
    """The definitions (name, kind, local, path, line), the mentions (name, owner) and the quoted includes of one C file. A local definition (static, or a macro or
    an enum value of a .c file) is seen only by its file and the files that include it."""

    def __init__(self, path, text):
        self.path, self.defs, self.uses, self.fields, self.includes, self.pastes, self.params, self.members = path, [], [], [], [], [], [], {}
        self.functions = set()
        self.binds = []   # (variable, owner, setting, the names of its registration)
        self.judged, self.dot_c = path.startswith(JUDGED), path.endswith('.c')
        self.code(self.directives(blank_comments(text)))

    def define(self, name, kind, local, line):
        if self.judged and not (kind in ('function', 'variable') and not local and self.path.startswith('test/')):
            self.defs.append((name, kind, local and self.dot_c, self.path, line))

    def directives(self, text):
        """#define defines a macro (the names of its body belong to it), #include is recorded, #if/#ifdef/#elif use the names they test. The lines of #if 0 and
        of the #else of #if 1 are dropped. Returns the code with each directive line blanked."""
        out, live, const, lines, n, staged = [], [], [], text.split('\n'), 0, []
        while n < len(lines):
            first, line = n, lines[n]
            while line.endswith('\\') and n + 1 < len(lines):
                n += 1
                line = line[:-1] + ' ' + lines[n]
            n += 1
            d = re.match(r'\s*#\s*(\w+)\s*(.*)', line)
            if not d:
                out.append(line if all(live) else '')
                if line.strip():
                    staged = []
                continue
            out.extend([''] * (n - first))
            word, rest = d.group(1), d.group(2).strip()
            if word in ('if', 'ifdef', 'ifndef'):
                c = re.fullmatch(r'0|1|false|true', rest) if word == 'if' else None
                live.append(c is None or c.group(0) in ('1', 'true'))
                const.append(c is not None)
            elif word in ('elif', 'else') and live:
                live[-1] = not live[-1] if const[-1] else True
            elif word == 'endif' and live:
                live.pop()
                const.pop()
            if not all(live):
                continue
            if word == 'define':
                m = re.match(r'([A-Za-z_]\w*)(.*)', rest)
                if m:
                    staged.append(m.group(1))
                    self.define(m.group(1), 'macro', True, first + 1)
                    self.uses += [(t, m.group(1)) for t in IDENT.findall(m.group(2))]
                    self.pastes += pastes(m.group(2))
            elif word == 'include':
                m = re.match(r'["<]([^">]+)[">]', rest)
                if m:
                    self.includes.append(m.group(1))
                    self.params.append((m.group(1), staged))
                staged = []
            elif word in ('if', 'ifdef', 'ifndef', 'elif'):
                self.uses += [(t, None) for t in IDENT.findall(rest) if t != 'defined']
        return '\n'.join(out)

    def code(self, text):
        """At brace depth 0 a declaration runs to its ; or to the } that closes a function body. In it, a name after a type and before ( declares a function (a
        definition when a { follows its parameters, a prototype when a ; does); a name after a type, or after the , of the same declaration, and before =, [, ; or ,
        defines a variable. A typedef or an extern declaration defines nothing. The names of a body or of an initializer belong to that definition (their owner).
        PG_FUNCTION_INFO_V1(name) declares: the use of name is the SQL that names it. The body of an enum defines its values."""
        line, depth, paren, prev, owner = 1, 0, 0, None, None
        decl, store, fn, enums, item, finfo, ptr, value, attr = None, set(), None, [], False, False, False, None, False
        tdef = None   # [first use, line, name, values] of the typedef being read: an enum type is used where one of its values is
        regs = []     # for each open ( and {: [setting, names] when it registers a setting, else None
        toks = TOKEN.findall(text)
        nxt_at = [None] * len(toks)
        nxt = None
        for i in range(len(toks) - 1, -1, -1):
            nxt_at[i] = nxt
            if toks[i] != '\n':
                nxt = toks[i]
        for i, t in enumerate(toks):
            if t == '\n':
                line += 1
                continue
            if t in ('(', '{'):
                name = nxt_at[i] if (nxt_at[i] or '').startswith('"sift.') and (t == '{' or REGISTER.fullmatch(prev or '')) else None
                regs.append([name[1:-1], []] if name else None)
            elif t in (')', '}') and regs:
                regs.pop()
            reg = regs[-1] if regs else None
            if reg is not None and IDENT.fullmatch(t):
                reg[1].append(t)
            if t[0] in '"\'':
                if reg is None:
                    self.uses += [(n, owner) for n in IDENT.findall(t)]
                prev = t
                continue
            if t == '{':
                if prev == 'enum' or self.after_enum_tag(toks, i):
                    enums.append(depth + 1)
                    item = True
                elif depth == 0 and fn is not None:
                    self.functions.add(fn[0])
                    self.define(*fn)
                    owner = fn[0]
                depth += 1
            elif t == '}':
                depth -= 1
                if enums and enums[-1] > depth:
                    enums.pop()
                    if value:
                        self.define(*value)
                    value = None
                if depth == 0 and fn is not None and owner == fn[0]:
                    decl, store, fn, owner = None, set(), None, None
            elif t == '(':
                attr = attr or (depth == 0 and paren == 0 and (prev or '').startswith(('pg_attribute_', '__attribute__', 'pg_nodiscard', 'pg_noreturn')))
                ptr = depth == 0 and paren == 0 and nxt_at[i] == '*' and fn is None
                paren += 1
            elif t == ')':
                paren -= 1
                finfo, ptr = finfo and paren > 0, ptr and paren > 0
                if attr and paren == 0:
                    attr, prev = False, 'int'
                    continue
            elif t == ';' and depth == 0:
                if tdef and tdef[2]:
                    self.define(tdef[2], 'type', True, tdef[1])
                    self.members[tdef[2]] = tdef[3]
                    self.uses[tdef[0]:] = [(n, tdef[2]) for n, _ in self.uses[tdef[0]:] if n != tdef[2]]
                decl, store, fn, owner, finfo, tdef = None, set(), None, None, False, None
            elif t == ',' and enums and enums[-1] == depth and paren == 0:
                item = True
            elif IDENT.fullmatch(t):
                if enums and enums[-1] == depth and paren == 0 and item and nxt_at[i] != '(':
                    if tdef:
                        tdef[3].append(t)
                    if value and nxt_at[i] == '=':
                        self.define(*value)
                    first = prev in ('{', 'enum') or toks_before(toks, i) == '{'
                    zero = nxt_at[i] == '=' and zero_at(toks, i)
                    value, item = (None if first or zero else (t, 'enum value', True, line)), False
                elif attr and t in ('constructor', 'destructor'):
                    store.add('runtime')
                elif depth == 0 and paren == 0 and t in STORAGE:
                    store.add(t)
                    if t == 'typedef':
                        tdef = [len(self.uses), line, None, []]
                elif tdef and not tdef[2] and depth == 0 and (paren == 0 and nxt_at[i] in (';', ',', '[') or paren == 1 and prev == '*' and nxt_at[i] == ')'):
                    tdef[2] = t
                elif depth == 0 and paren == 0 and t == 'PG_FUNCTION_INFO_V1':
                    finfo = True
                elif depth == 0 and paren == 1 and finfo or depth == 0 and prev in ('struct', 'union') and nxt_at[i] == ';' and not store:
                    pass
                elif depth == 0 and paren == 1 and ptr and t != 'const':
                    decl, owner, ptr = t, t, False
                    if not store & {'typedef', 'extern'}:
                        self.define(t, 'variable', 'static' in store, line)
                elif depth == 0 and paren == 0 and not t.startswith(('pg_attribute_', '__attribute__')) and self.declarator(t, prev, nxt_at[i], decl):
                    decl = t
                    defines = not store & {'typedef', 'extern'}
                    if nxt_at[i] == '(':
                        if 'extern' in store and self.path.endswith('.h') and t.startswith('sift_'):
                            self.define(t, 'prototype', False, line)
                        fn = (t, 'function', 'static' in store, line) if defines and 'runtime' not in store else None
                    else:
                        owner = t
                        if defines:
                            self.define(t, 'variable', 'static' in store, line)
                elif reg is not None and prev == '&':
                    self.binds.append((t, owner, *reg))
                else:
                    (self.fields if prev in ('.', '->') else self.uses).append((t, owner))
            prev = t

    @staticmethod
    def declarator(t, prev, nxt, decl):
        typed = prev is not None and prev not in NOT_TYPE and (IDENT.fullmatch(prev) or prev == '*' or (prev == ',' and decl is not None))
        return t not in KEYWORDS and typed and nxt in ('(', '=', '[', ';', ',')

    @staticmethod
    def after_enum_tag(toks, i):
        """Is the { at toks[i] the body of `enum TAG {`?"""
        k = [t for t in toks[max(0, i - 6):i] if t != '\n']
        return len(k) >= 2 and k[-2] == 'enum' and IDENT.fullmatch(k[-1]) is not None


def pastes(body):
    """The names a macro body builds with ##, as patterns: ak_##s##_scalar gives ak_(\\w+)_scalar, whose captured parts must be names the tree mentions."""
    params = re.match(r'\(([^)]*)\)', body)
    params = {p.strip() for p in params.group(1).split(',')} if params else set()
    out = []
    for m in re.finditer(r'\w+(?:\s*##\s*\w+)+', body):
        parts = re.split(r'\s*##\s*', m.group(0))
        if any(p in params for p in parts):
            out.append(re.compile(''.join(r'(\w+)' if p in params else re.escape(p) for p in parts)))
    return out


def toks_before(toks, i):
    j = i - 1
    while j >= 0 and toks[j] == '\n':
        j -= 1
    return toks[j] if j >= 0 else None


def zero_at(toks, i):
    """Is the enum value at toks[i] given = 0?"""
    rest = [t for t in toks[i + 1:i + 6] if t != '\n']
    return rest[:3] in (['=', '0', ','], ['=', '0', '}']) or rest[:2] == ['=', '0'] and len(rest) == 2


def text_uses(path, text):
    """The names a script or a SQL file uses: a SQL file names a C function by AS 'library', 'name'; a script by any word (a gdb breakpoint, a probe)."""
    return C_NAME.findall(text) if path.endswith(SQL) else IDENT.findall(text)


def resolve(includer, name, files):
    """The tracked file a quoted #include names: beside the includer, else under one of the include roots."""
    for base in (posixpath.dirname(includer),) + INCLUDE_ROOTS:
        p = posixpath.normpath(posixpath.join(base, name))
        if p in files:
            return p
    return None


def built_by_make(makefile, files):
    """The .c files of src/ the OBJS wildcard of the Makefile matches."""
    m = re.search(r'^OBJS\s*=.*\$\(wildcard ((?:[^()]|\$\([^()]*\))*)\)', makefile, re.M)
    pats = [re.escape(p.replace('$(SRC)', 'src').replace('$(PG)', 'postgres')).replace(r'\*', '[^/]*') for p in m.group(1).split()] if m else []
    return {f for f in files if any(re.fullmatch(p, f) for p in pats)}


def analyze(files, makefile, allow):
    """The findings, sorted: (path, line, message), for files {path: text}."""
    cfiles, uses_by_file = {}, {}
    for path, text in files.items():
        if path.endswith(C_FILES):
            cfiles[path] = CFile(path, text)
        elif path.endswith(SCRIPTS + SQL + MAKE) or posixpath.basename(path) == 'Makefile':
            uses_by_file[path] = [(n, None) for n in text_uses(path, text)]
    included_by = {}
    for f in cfiles.values():
        uses_by_file[f.path] = f.uses
        for inc in f.includes:
            p = resolve(f.path, inc, files)
            if p:
                included_by.setdefault(p, set()).add(f.path)
        # the macros right before the #include of an outside template (lib/sort_template.h, lib/simplehash.h) are its parameters
        f.uses += [(m, None) for inc, staged in f.params if resolve(f.path, inc, files) is None for m in staged]
    # a registration that names a hook function reads the setting through it; one that does not only binds the variable
    functions = {name for f in cfiles.values() for name in f.functions}
    settings = {}
    for f in cfiles.values():
        for var, owner, setting, names in f.binds:
            if functions.intersection(names):
                f.uses.append((var, owner))
            else:
                settings[var] = setting
    seen_by = {}
    def units(path):
        """The .c files whose translation unit holds path: it, and every .c file that includes it, directly or not."""
        if path not in seen_by:
            out, todo = {path}, [path]
            while todo:
                for u in included_by.get(todo.pop(), ()):
                    if u not in out:
                        out.add(u)
                        todo.append(u)
            seen_by[path] = {u for u in out if u.endswith('.c')}
        return seen_by[path]
    macros = {d[0] for f in cfiles.values() for d in f.defs if d[1] == 'macro'}
    # a function a macro names (SV_FN(sum)(...)) is not judged by the macro's name; a macro named __x stands in for a compiler builtin that outside headers call
    # a name after . or -> is a member, not a use of a function or variable of that name; a macro there is still expanded
    for f in cfiles.values():
        f.uses += [(d[0], None) for d in f.defs if d[1] != 'macro' and d[0] in macros] + [(n, o) for n, o in f.fields if n in macros]
    defs = [d for f in cfiles.values() for d in f.defs
            if not (d[1] == 'prototype' and d[0] in functions)
            and d[0] not in allow and not (d[1] != 'macro' and d[0] in macros) and not (d[1] == 'macro' and d[0].startswith('__'))]
    templates = [t for f in cfiles.values() for t in f.pastes]
    # mentions[name] = [(file, owner)]: one entry per mention, an owner a (name, file) whose definition the mention sits in
    mentions = {}
    names = {d[0] for d in defs} | {v for f in cfiles.values() for vs in f.members.values() for v in vs}
    for path, us in uses_by_file.items():
        for n, o in us:
            if n in names and n != o:
                mentions.setdefault(n, []).append((path, o))
    mentioned = {n for us in uses_by_file.values() for n, _ in us}
    pasted = {d[0] for d in defs if any((m := t.fullmatch(d[0])) and all(g in mentioned or g.isdigit() for g in m.groups()) for t in templates)}
    defs = [d for d in defs if d[0] not in pasted]
    for f in cfiles.values():
        for name, values in f.members.items():
            mentions.setdefault(name, []).extend(m for v in values for m in mentions.get(v, ()))
    dead = set()
    while True:
        now = set()
        for name, kind, local, path, line in defs:
            scope = units(path) if local else None
            if not any((scope is None or not scope.isdisjoint(units(f))) and (o is None or (o, f) not in dead)
                       for f, o in mentions.get(name, ())):
                now.add((name, path))
        if now == dead:
            break
        dead = now
    out = [(path, line, f'setting {settings[name]}: nothing reads its variable {name}' if kind == 'variable' and name in settings else f'{kind} {name}: nothing uses it')
           for name, kind, local, path, line in defs if (name, path) in dead]
    built = built_by_make(makefile, files)
    for path in files:
        if path.startswith(JUDGED) and path.endswith(('.h', '.inc')) and path not in included_by:
            out.append((path, 1, 'header: nothing includes it'))
        if path.startswith(('src/', 'postgres/')) and path.endswith('.c') and path not in built and path not in included_by:
            out.append((path, 1, 'file: the library does not build it and nothing includes it'))
    return sorted(set(out))


def git_files(root, *opts):
    return set(subprocess.run(['git', 'ls-files', '-z', *opts, '--', *USE_DIRS], cwd=root, capture_output=True, check=True).stdout.decode().split('\0')) - {''}


def tracked(root):
    """The files of the work tree git knows or would add: deleted ones are gone, new ones are judged."""
    out = {}
    for n in sorted(git_files(root, '--cached', '--others', '--exclude-standard') - git_files(root, '--deleted')):
        if (n.endswith(C_FILES + SCRIPTS + SQL + MAKE) or posixpath.basename(n) == 'Makefile') and not n.startswith('test/expected/'):
            with open(os.path.join(root, n), encoding='utf-8', errors='replace') as fh:
                out[n] = fh.read()
    return out


def allowed(path):
    return {l.split()[0] for l in open(path) if l.strip() and not l.startswith('#')}


def report(found):
    for path, line, msg in found:
        print(f'{path}:{line}: {msg}')
    if found:
        print(f'dead-code: {len(found)} dead definitions or files: delete them (a setting with its registration and every SET of it), or wire up the caller that should use them')
        return 1
    print('dead-code: every function, variable, macro, enum value, header and .c file of src/ and test/unit has a use')
    return 0


SELFTEST = {
    'include/ghost.h': 'extern int sift_obsolete(void);\nextern int sift_deep(void);\nextern int sift_bridge(void);\nextern int sift_embedded(void);\n',
    'sqlite/bridge.c': 'int sift_embedded(void) { return 1; }',
    'rust/bridge.rs': 'pg_call!(bridge, sift_bridge, (), i32);',
    'src/a/ops.c': '''#include "a/ops.h"
#include "a/used.h"
static int cb_live(int x) { return x + LOCAL_USED + KIND_A + KIND_B + MODE_LIVE; }
static int cb_of_dead_table(int x) { return x; }
static int only_dead_calls(void) { return 1; }
static int dead_caller(void) { return only_dead_calls(); }
static int self_only(int n) { return n ? self_only(n - 1) : 0; }
static int pg_attribute_printf(1, 2) under_if0(const char *f, ...) { return 2; }
#if 0
static int f0(void) { return under_if0(); }
#endif
#define LOCAL_USED 3
#define LOCAL_DEAD 4
enum Kind { KIND_ZERO, KIND_A, KIND_MID, KIND_B, KIND_EXPL_NEXT, KIND_C = 7, KIND_DEAD };
enum Mode { MODE_DEFAULT = 0, MODE_LIVE = 1 };
static const int unused_table[] = { 1, 2 };
static int (*const dead_tab[])(int) = { cb_of_dead_table };
const OpsRoutine ops_live = { .cb = cb_live, .field_named = cb_live };
static int field_named(void) { return ops_live.field_named + ops_live.cb->field_named; }
int sift_extern_dead(void) { return 0; }
PG_FUNCTION_INFO_V1(sift_sql_live);
Datum
sift_sql_live(PG_FUNCTION_ARGS) { return 0; }
PG_FUNCTION_INFO_V1(sift_sql_dead);
Datum
sift_sql_dead(PG_FUNCTION_ARGS) { return 0; }
void *sift_by_dlsym(void) { return 0; }
''',
    'src/a/ops.h': '''#ifndef A_OPS_H
#define A_OPS_H
extern const OpsRoutine ops_live;
int sift_extern_dead(void);
static inline int header_dead(void) { return 0; }
static inline int header_unit(void) { return 1; }
#endif
''',
    'src/a/used.h': '#define HEADER_MACRO_LIVE 1\n#define ST_SORT sort_ints\n#define ST_ELEMENT_TYPE int\n#include "lib/sort_template.h"\n#define FIELD_MACRO cb\n',
    'src/a/orphan.h': '#define ORPHAN 1\n',
    'src/a/types.c': '''typedef struct Live { int a; } Live;
typedef struct Dead { struct Dead *next; Live l; } Dead;
typedef int (*DeadFn) (int x);
typedef unsigned LiveWord;
typedef enum ValuesUsed { VU_A, VU_B } ValuesUsed;
struct Declared;
typedef struct Declared { int a; } Declared;
static LiveWord word_of(void) { return sizeof(Live) + VU_A + VU_B; }
int sift_types(void) { return word_of(); }
__attribute__((constructor)) static void runtime_init(void) {}
''',
    'src/a/b/c/d/e/deep.c': 'void sift_deep(void) {}\n',
    'src/a/gucs.c': '''static bool guc_read;
static bool guc_unread;
static int guc_hooked;
static bool guc_called;
static bool check_hooked(int *newval, void **extra, GucSource source) { return *newval >= 0; }
static const SiftTestBoolGuc gucs[] = {
	{"sift.test_read", "Testing: read below.", &guc_read},
	{"sift.test_unread", "Testing: bound, never read.", &guc_unread},
};
int sift_gucs(void) {
	sift_test_bool_gucs(gucs);
	DefineCustomIntVariable("sift.hooked", "d", NULL, &guc_hooked, 0, 0, 9, PGC_USERSET, 0, check_hooked, NULL, NULL);
	DefineCustomBoolVariable("sift.called", "d", NULL, &guc_called, false, PGC_USERSET, 0, NULL, NULL, NULL);
	return guc_read;
}
''',
    'src/a/list.c': '#define LIST(X) X(one)\n#define ITEM(n) n,\nenum List { LIST(ITEM) };\n',
    'src/a/user.c': '#include "a/ops.h"\n#include "a/used.h"\nint sift_user(void) { return ops_live.FIELD_MACRO(HEADER_MACRO_LIVE) + sift_types() + sift_gucs(); }\n',
    'src/a/static_unit.c': 'static int unit_static(void) { return 1; }\n',
    'sql/pg_sift--1.0.sql': "CREATE FUNCTION f() RETURNS int AS 'MODULE_PATHNAME', 'sift_sql_live' LANGUAGE C;\nSELECT sift_sql_dead();\n",
    'test/t/gdb.sh': 'gdb -ex "break sift_user" -ex "call sift_by_dlsym()"\n',
    'test/unit/t.c': '#include "ghost.h"\n#include "a/static_unit.c"\n#include "a/ops.h"\nint main(void) { return unit_static() + header_unit(); }\n',
}
SELFTEST_MAKEFILE = 'OBJS = $(patsubst %.c,%.o,$(wildcard $(SRC)/*/*.c $(SRC)/*/*/*.c))\n'
SELFTEST_WANT = [
    ('include/ghost.h', 1, 'prototype sift_obsolete: nothing uses it'),
    ('src/a/b/c/d/e/deep.c', 1, 'file: the library does not build it and nothing includes it'),
    ('src/a/b/c/d/e/deep.c', 1, 'function sift_deep: nothing uses it'),
    ('src/a/gucs.c', 2, 'setting sift.test_unread: nothing reads its variable guc_unread'),
    ('src/a/gucs.c', 4, 'setting sift.called: nothing reads its variable guc_called'),
    ('src/a/ops.c', 4, 'function cb_of_dead_table: nothing uses it'),
    ('src/a/ops.c', 5, 'function only_dead_calls: nothing uses it'),
    ('src/a/ops.c', 6, 'function dead_caller: nothing uses it'),
    ('src/a/ops.c', 7, 'function self_only: nothing uses it'),
    ('src/a/ops.c', 8, 'function under_if0: nothing uses it'),
    ('src/a/ops.c', 13, 'macro LOCAL_DEAD: nothing uses it'),
    ('src/a/ops.c', 14, 'enum value KIND_DEAD: nothing uses it'),
    ('src/a/ops.c', 14, 'enum value KIND_EXPL_NEXT: nothing uses it'),
    ('src/a/ops.c', 16, 'variable unused_table: nothing uses it'),
    ('src/a/ops.c', 17, 'variable dead_tab: nothing uses it'),
    ('src/a/ops.c', 19, 'function field_named: nothing uses it'),
    ('src/a/ops.c', 20, 'function sift_extern_dead: nothing uses it'),
    ('src/a/ops.c', 26, 'function sift_sql_dead: nothing uses it'),
    ('src/a/ops.h', 5, 'function header_dead: nothing uses it'),
    ('src/a/orphan.h', 1, 'header: nothing includes it'),
    ('src/a/orphan.h', 1, 'macro ORPHAN: nothing uses it'),
    ('src/a/types.c', 2, 'type Dead: nothing uses it'),
    ('src/a/types.c', 3, 'type DeadFn: nothing uses it'),
    ('src/a/types.c', 7, 'type Declared: nothing uses it'),
]


def selftest():
    got = analyze(SELFTEST, SELFTEST_MAKEFILE, {'main'})
    if got != SELFTEST_WANT:
        missing = [w for w in SELFTEST_WANT if w not in got]
        extra = [g for g in got if g not in SELFTEST_WANT]
        print(f'dead-code selftest: FAIL\n  missed: {missing}\n  wrongly flagged: {extra}')
        return 1
    print('dead-code selftest: ok (dead functions, statics, transitive callers, #if 0, macros, enum values, variables, types, ops tables, member names, constructors, settings nothing reads, SQL and string uses, unit includes, headers, files)')
    return 0


def main():
    if sys.argv[1:] == ['--selftest']:
        return selftest()
    root = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..'))
    files = tracked(root)
    with open(os.path.join(root, 'Makefile')) as fh:
        makefile = fh.read()
    return report(analyze(files, makefile, allowed(os.path.join(root, 'scripts/check/dead-code.allow'))))


if __name__ == '__main__':
    sys.exit(main())
