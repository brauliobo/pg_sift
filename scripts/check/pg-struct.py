#!/usr/bin/env python3
"""Structural checks of the PostgreSQL memory and error idioms that a compiler does not see, over every tracked src/*.c and src/*.h (well under a second):
  mcxt_switch_leak         a return after `old = MemoryContextSwitchTo(...)` and before `MemoryContextSwitchTo(old)`: the caller goes on in the callee's context, and what it
                           allocates there lives as long as that context (or dies with it). Switch back before every return.
  pfree_before_alloc       pfree(s->p) and then an allocation before s->p is given a new value: an ERROR raised by the allocation leaves s->p dangling, and the cleanup of s frees it
                           again. Allocate first, then free the old block and store the new one.
  regrow_cap_before_alloc  s->cap grown before the allocation of the larger buffer: an ERROR raised by it leaves a capacity the buffer does not have, and the next write overruns it.
                           Allocate the buffer, then store the capacity.
  pg_try_volatile          a non-volatile local or parameter assigned inside PG_TRY() and read in PG_CATCH()/PG_FINALLY(), or after a PG_CATCH() that swallows the error: longjmp()
                           may restore the value it had at the setjmp(). Declare it volatile.
pfree_before_alloc and regrow_cap_before_alloc are ratchets: the sites of scripts/check/pfree-before-alloc.allow (FILE<TAB>FUNCTION<TAB>EXPRESSION) predate the check; a new site
fails, and an allowed one that is fixed must leave the file.
  scripts/check/pg-struct.py             check the tree
  scripts/check/pg-struct.py FILE...     check those files only (the allowlist still applies)
  scripts/check/pg-struct.py --selftest"""
import os, re, subprocess, sys

ALLOW = 'scripts/check/pfree-before-alloc.allow'
RATCHET = ('pfree_before_alloc', 'regrow_cap_before_alloc')
ALLOC = re.compile(r'\b(palloc0?|palloc_extended|repalloc0?|repalloc_huge|MemoryContextAlloc\w*|pstrdup|pnstrdup|psprintf|SIFT_REGROW|sift_regrow\w*)\s*\(')
FUNC = re.compile(r'^[A-Za-z_][\w \t\*]*?\b([A-Za-z_]\w*)\s*\(([^;{]*?)\)\s*$', re.M)
SWITCH = re.compile(r'\b([A-Za-z_]\w*)\s*=\s*MemoryContextSwitchTo\s*\(')
EVENT = re.compile(r'(?P<open>\{)|(?P<close>\})|(?P<ret>\breturn\b[^;]*)|\bMemoryContextSwitchTo\s*\(\s*(?P<restore>[A-Za-z_]\w*)\s*\)')
MEMBER = r'[A-Za-z_]\w*(?:(?:->|\.)[A-Za-z_]\w*)+'
PFREE = re.compile(r'\bpfree\s*\(\s*(' + MEMBER + r')\s*\)')
CAP = re.compile(r'(?<![\w>.])(' + MEMBER + r')\s*(\*=|<<=|\+=|=(?!=))')
CAPNAME = re.compile(r'(?:->|\.)(?:cap|capacity|max\w*|\w+cap|\w+_cap)$')
TRY = re.compile(r'\b(PG_TRY|SIFT_PG_TRY_QUIET)\s*\(')
CATCH = re.compile(r'\b(PG_CATCH|PG_FINALLY|SIFT_PG_CATCH_QUIET)\s*\(')
END = re.compile(r'\b(PG_END_TRY|SIFT_PG_END_TRY_QUIET|PG_END_TRY_QUIET)\s*\(')
SET = re.compile(r'(?:^|[;{}]|\belse\b|\)\s)\s*([A-Za-z_]\w*)\s*(?:[-+*/|&^]|<<|>>)?=(?!=)|\b([A-Za-z_]\w*)\s*(?:\+\+|--)|(?:\+\+|--)\s*([A-Za-z_]\w*)\b')
RAISE = re.compile(r'\b(PG_RE_THROW|sift_error_(?:re)?throw|pg_re_throw|AbortCurrentTransaction)\s*\(|\b(ereport|elog)\s*\(\s*(ERROR|FATAL|PANIC)')
KEYWORDS = {'if', 'else', 'for', 'while', 'do', 'switch', 'case', 'return', 'sizeof', 'goto'}


def strip(src):
    keep = lambda m: '\n' * m.group(0).count('\n')
    src = re.sub(r'/\*.*?\*/', keep, src, flags=re.S)
    src = re.sub(r'//[^\n]*', keep, src)
    src = re.sub(r"'(\\.|[^'\\\n])*'", lambda m: "'" + ' ' * (len(m.group(0)) - 2) + "'", src)
    src = re.sub(r'"(\\.|[^"\\\n])*"', lambda m: '"' + ' ' * (len(m.group(0)) - 2) + '"', src)
    return re.sub(r'^[ \t]*#[^\n]*(\\\n[^\n]*)*', keep, src, flags=re.M)


def functions(src):
    """(name, params, first line, body lines): a definition is a signature at column 0 and a body from a `{` at column 0 to the next `}` at column 0"""
    lines = src.split('\n')
    i = 0
    while i < len(lines):
        if lines[i] == '{':
            j = i - 1
            while j > 0 and lines[j].strip() and not lines[j].rstrip().endswith((';', '}')) and not re.match(r'^[A-Za-z_]', lines[j]):
                j -= 1
            head = '\n'.join(lines[j:i])
            end = i + 1
            while end < len(lines) and not lines[end].startswith('}'):
                end += 1
            m = re.match(r'(?s).*?\b([A-Za-z_]\w*)\s*\((.*)\)\s*$', head)
            if m and m.group(1) not in KEYWORDS and '=' not in head.split('(')[0]:
                yield m.group(1), m.group(2), i + 1, lines[i:end + 1]
            i = end
        i += 1


def branch(text, at):
    """whether the block opened at AT runs only on some paths: the body of an if, else, loop, switch or PG_CATCH()"""
    last = re.split(r'[{}]', text[:at])[-1]
    while re.search(r'\([^()]*\)', last):
        last = re.sub(r'\([^()]*\)', '', last)
    head = last.split(';')[-1]
    return bool(re.match(r'\s*(if|else|for|while|do|switch|case|default)\b', head) or (not head.strip() and CATCH.search(last) and 'FINALLY' not in last))


def mcxt_switch_leak(name, params, first, body):
    """live: the variables a switch saved, each with the depth of its block and the depth of the branch that restored it (None while not restored)"""
    text = '\n'.join(body)
    live, branches = {}, []
    events = sorted([(m.start(), 'switch', m.group(1)) for m in SWITCH.finditer(text)] + [(m.start(), m.lastgroup, m.group(m.lastgroup)) for m in EVENT.finditer(text)])
    for at, kind, word in events:
        depth = len(branches)
        if kind == 'open':
            branches.append(branch(text, at))
        elif kind == 'close':
            if branches:
                branches.pop()
            live = {v: (d, None if r is not None and depth - 1 < r else r) for v, (d, r) in live.items() if depth - 1 >= d}
        elif kind == 'switch':
            live[word] = (depth, None)
        elif kind == 'restore' and word in live:
            d, r = live[word]
            within = [k + 1 for k in range(d, depth) if branches[k]]
            if within:
                live[word] = (d, r or within[0])
            else:
                del live[word]
        elif kind == 'ret':
            active = sorted(v for v, (d, r) in live.items() if r is None)
            if active and not any(re.search(r'\b%s\b' % v, word) for v in active):
                yield first + text.count('\n', 0, at), ','.join(active), 'return in the context switched to: MemoryContextSwitchTo(%s) first' % active[0]


def pfree_before_alloc(name, params, first, body):
    for n, line in enumerate(body):
        for m in PFREE.finditer(line):
            expr = m.group(1)
            rest = [line[m.end():]] + body[n + 1:]
            for k, text in enumerate(rest):
                if re.search(r'\breturn\b|\bbreak\b|\bcontinue\b|\bgoto\b', text):
                    break
                assign = re.search(r'(?<![\w>.])' + re.escape(expr) + r'\s*=(?!=)', text)
                alloc = ALLOC.search(text)
                if alloc and (not assign or alloc.start() < assign.start() or ALLOC.search(text[assign.end():])):
                    yield first + n, expr, 'pfree(%s) before %s(): its ERROR leaves %s dangling; allocate first, then free and store' % (expr, alloc.group(1), expr)
                    break
                if assign:
                    break


def regrow_cap_before_alloc(name, params, first, body):
    for n, line in enumerate(body):
        for m in CAP.finditer(line):
            expr = m.group(1)
            rhs = line[m.end():]
            if not CAPNAME.search(expr) or ALLOC.search(rhs) or (m.group(2) == '=' and not re.search(re.escape(expr) + r'\b', rhs)):
                continue
            for text in body[n + 1:n + 4]:
                if re.search(r'\breturn\b|^\s*}\s*$', text):
                    break
                alloc = ALLOC.search(text)
                if alloc:
                    yield first + n, expr, '%s grown before %s(): its ERROR leaves a capacity the buffer does not have; allocate, then store it' % (expr, alloc.group(1))
                    break


def declared(var, params, text):
    if re.search(r'\b' + var + r'\s*(\[[^\]]*\]\s*)?(,|$)', params.replace('\n', ' ')):
        return re.search(r'\bvolatile\b[^,]*\b' + var + r'\b', params) is None
    m = re.search(r'^[ \t]+(?!return\b|else\b|case\b|goto\b)(?:const\s+|unsigned\s+|signed\s+|struct\s+|enum\s+|volatile\s+)*[A-Za-z_]\w*[\s\*]+(?:const\s+|volatile\s+|\*\s*)*'
                  + var + r'\s*(=[^=]|;|,|\[)', text, re.M)
    if m is None:
        m = re.search(r'^[ \t]+' + var + r'\s*(=[^;]*)?,[ \t]*$', text, re.M)
        if m is None:
            return False
        stmt = text[text.rfind(';', 0, m.start()) + 1:m.end()]
        return 'volatile' not in stmt and 'static' not in stmt
    return 'volatile' not in m.group(0) and not re.search(r'\bstatic\b', m.group(0))


def pg_try_volatile(name, params, first, body):
    text = '\n'.join(body)
    for t in TRY.finditer(text):
        c = CATCH.search(text, t.end())
        e = END.search(text, t.end())
        if not c or not e or c.start() > e.start():
            continue
        tried, handler = text[t.end():c.start()], text[c.end():e.start()]
        inner = set(re.findall(r'^[ \t]+(?:const\s+)?[A-Za-z_]\w*[\s\*]+([A-Za-z_]\w*)\s*(?:=[^=]|;|\[)', tried, re.M))
        after = text[e.end():] if c.group(1) != 'PG_FINALLY' and not RAISE.search(handler) else ''
        seen = set()
        for m in SET.finditer(tried):
            var = m.group(1) or m.group(2) or m.group(3)
            if var in seen or var in inner or var in KEYWORDS or not declared(var, params, text[:t.start()]):
                continue
            seen.add(var)
            reset = re.compile(r'\b' + var + r'\s*=(?!=)')
            read = re.search(r'\b' + var + r'\b', reset.sub('', handler)) or (not reset.search(handler) and re.search(r'\b' + var + r'\b', after))
            if read:
                line = first + text.count('\n', 0, t.end() + m.start(m.lastindex))
                yield line, var, '%s is set in PG_TRY() and read after the longjmp of an ERROR: declare it volatile' % var


RULES = {mcxt_switch_leak: ('MemoryContextSwitchTo',), pfree_before_alloc: ('pfree',), regrow_cap_before_alloc: ('cap', 'max'), pg_try_volatile: ('_TRY',)}


PLANNER_NODE = re.compile(r'\b(PathTarget|Path|RelOptInfo|IndexOptInfo|RestrictInfo|PlannerInfo|Query)\s+(\w+)\s*=\s*\{([^;]*)\};')
UNTAGGED = {'postgres/test/bridge.c': 1}  # Remove with the tagged bridge index fixture.


def scan(path, src):
    src = strip(src)
    remaining = UNTAGGED.get(path, 0)
    for m in PLANNER_NODE.finditer(src):
        kind, var, init = m.groups()
        if re.search(r"^(?:\s*T_|[^{}]*?\.type\s*=\s*T_)" + kind + r"\b", init):
            continue
        if remaining and kind == 'IndexOptInfo':
            remaining -= 1
            continue
        yield 'untagged_node', path, var, kind, src.count('\n', 0, m.start()) + 1, \
            'initialize %s with .type = T_%s so typed readers see its fields' % (var, kind)
    for name, params, first, body in functions(src):
        text = '\n'.join(body)
        for fn, words in RULES.items():
            if any(w in text for w in words):
                for line, expr, msg in fn(name, params, first, body):
                    yield fn.__name__, path, name, expr, line, msg


def load_allow():
    allow = set()
    if os.path.exists(ALLOW):
        for row in open(ALLOW):
            if row.strip() and not row.startswith('#'):
                allow.add(tuple(row.rstrip('\n').split('\t')))
    return allow


def run(paths, full):
    allow, bad, used = load_allow(), [], set()
    for path in paths:
        with open(path, errors='replace') as f:
            src = f.read()
        for rule, p, fn, expr, line, msg in scan(path, src):
            key = (p, fn, expr)
            if rule in RATCHET and key in allow:
                used.add(key)
                continue
            bad.append('%s:%d: %s: %s (%s)' % (p, line, rule, msg, fn))
    if full:
        bad += ['%s: %s %s: an allowed site is gone: remove the row' % (ALLOW, '\t'.join(k[:2]), k[2]) for k in sorted(allow - used)]
    for b in bad:
        print(b)
    print('pg-struct: %d files, %d problems' % (len(paths), len(bad)))
    return 1 if bad else 0


SELFTEST = [
    ('untagged_node', 1, 'PathTarget target = {.exprs = exprs};'),
    ('untagged_node', 1, 'Path path = {.type = T_PathTarget};'),
    ('untagged_node', 0, 'PathTarget target = {.type = T_PathTarget, .exprs = exprs};'),
    ('untagged_node', 0, 'RelOptInfo copy = *rel;'),
    ('mcxt_switch_leak', 1, 'void\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tif (w->n)\n\t\treturn;\n\tMemoryContextSwitchTo(old);\n}\n'),
    ('mcxt_switch_leak', 0, 'void\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tif (w->n)\n\t{\n\t\tMemoryContextSwitchTo(old);\n\t\treturn;\n\t}\n'
                            '\tMemoryContextSwitchTo(old);\n\treturn;\n}\n'),
    ('mcxt_switch_leak', 0, 'void *\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tif (w->n)\n\t\treturn give_up(w, old);\n\tMemoryContextSwitchTo(old);\n\treturn w;\n}\n'),
    ('mcxt_switch_leak', 0, 'void *\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\tvoid *p = palloc(8);\n\n\tMemoryContextSwitchTo(old);\n\treturn p;\n}\n'),
    ('mcxt_switch_leak', 1, 'void\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tif (w->n)\n\t{\n\t\tMemoryContextSwitchTo(old);\n\t\treturn;\n\t}\n'
                            '\treturn;\n}\n'),
    ('mcxt_switch_leak', 0, 'void\nf(W *w)\n{\n\tif (w->n)\n\t{\n\t\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\t\tif (g())\n\t\t{\n\t\t\tMemoryContextSwitchTo(old);\n\t\t}\n'
                            '\t\telse\n\t\t{\n\t\t\tMemoryContextSwitchTo(old);\n\t\t}\n\t}\n\treturn;\n}\n'),
    ('mcxt_switch_leak', 1, 'void\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tfor (int i = 0; i < w->n; i++)\n\t{\n\t\tMemoryContextSwitchTo(old);\n\t}\n'
                            '\treturn;\n}\n'),
    ('mcxt_switch_leak', 0, 'void\nf(W *w)\n{\n\tMemoryContext old = MemoryContextSwitchTo(w->cxt);\n\n\tPG_TRY();\n\t{\n\t\tg();\n\t}\n\tPG_FINALLY();\n\t{\n'
                            '\t\tMemoryContextSwitchTo(old);\n\t}\n\tPG_END_TRY();\n\treturn;\n}\n'),
    ('pg_try_volatile', 1, 'int\nf(void)\n{\n\tint\t\t\tn = 0;\n\n\tPG_TRY();\n\t{\n\t\tg();\n\n\t\tn = 1;\n\t}\n\tPG_CATCH();\n\t{\n\t\th(n);\n\t\tPG_RE_THROW();\n\t}\n'
                           '\tPG_END_TRY();\n\treturn 0;\n}\n'),
    ('pfree_before_alloc', 1, 'void\nf(S *s, int n)\n{\n\tif (s->p != NULL)\n\t\tpfree(s->p);\n\ts->p = palloc(n);\n}\n'),
    ('pfree_before_alloc', 1, 'void\nf(S *s, int n)\n{\n\tpfree(s->p);\n\ts->q = palloc(n);\n\ts->p = s->q;\n}\n'),
    ('pfree_before_alloc', 0, 'void\nf(S *s, int n)\n{\n\tpfree(s->p);\n\ts->p = NULL;\n\ts->p = palloc(n);\n}\n'),
    ('pfree_before_alloc', 0, 'void\nf(S *s, int n)\n{\n\tvoid *p = palloc(n);\n\n\tpfree(s->p);\n\ts->p = p;\n}\n'),
    ('regrow_cap_before_alloc', 1, 'void\nf(S *s)\n{\n\ts->cap *= 2;\n\ts->v = repalloc(s->v, s->cap);\n}\n'),
    ('regrow_cap_before_alloc', 1, 'void\nf(S *s)\n{\n\ts->cap = Max(s->cap * 2, 64);\n\ts->v = repalloc(s->v, s->cap);\n}\n'),
    ('regrow_cap_before_alloc', 0, 'void\nf(S *s)\n{\n\ts->cap = 64;\n\ts->v = palloc(s->cap);\n}\n'),
    ('regrow_cap_before_alloc', 0, 'void\nf(S *s)\n{\n\ts->v = repalloc(s->v, s->cap * 2);\n\ts->cap *= 2;\n}\n'),
    ('pg_try_volatile', 1, 'int\nf(void)\n{\n\tint\t\t\tn = 0;\n\n\tPG_TRY();\n\t{\n\t\tn = g();\n\t}\n\tPG_CATCH();\n\t{\n\t\th(n);\n\t\tPG_RE_THROW();\n\t}\n\tPG_END_TRY();\n\treturn 0;\n}\n'),
    ('pg_try_volatile', 1, 'int\nf(void)\n{\n\tint\t\t\tn = 0;\n\n\tPG_TRY();\n\t{\n\t\tn++;\n\t}\n\tPG_CATCH();\n\t{\n\t\tFlushErrorState();\n\t}\n\tPG_END_TRY();\n\treturn n;\n}\n'),
    ('pg_try_volatile', 0, 'int\nf(void)\n{\n\tint\t\t\tn = 0;\n\n\tPG_TRY();\n\t{\n\t\tn = g();\n\t}\n\tPG_CATCH();\n\t{\n\t\tFlushErrorState();\n\t\tn = 0;\n\t}\n\tPG_END_TRY();\n\treturn n;\n}\n'),
    ('pg_try_volatile', 0, 'int\nf(void)\n{\n\tvolatile int n = 0;\n\n\tPG_TRY();\n\t{\n\t\tn = g();\n\t}\n\tPG_CATCH();\n\t{\n\t\th(n);\n\t\tPG_RE_THROW();\n\t}\n\tPG_END_TRY();\n\treturn n;\n}\n'),
    ('pg_try_volatile', 0, 'int\nf(void)\n{\n\tint\t\t\tn = 0;\n\n\tPG_TRY();\n\t{\n\t\tn = g();\n\t}\n\tPG_CATCH();\n\t{\n\t\th();\n\t\tPG_RE_THROW();\n\t}\n\tPG_END_TRY();\n\treturn n;\n}\n'),
]


def selftest():
    for rule, want, src in SELFTEST:
        got = [r for r in scan('t.c', src) if r[0] == rule]
        if len(got) != want:
            print('FAIL: %s finds %d sites, want %d, in:\n%s' % (rule, len(got), want, src))
            return 1
    print('pg-struct.py: selftest of %d cases of the 5 rules passed' % len(SELFTEST))
    return 0


if __name__ == '__main__':
    os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..'))
    if sys.argv[1:] == ['--selftest']:
        sys.exit(selftest())
    files = sys.argv[1:] or subprocess.check_output(['git', 'ls-files', 'include/*.h', 'postgres/*.c', 'postgres/*.h'], text=True).split()
    sys.exit(run(files, not sys.argv[1:]))
