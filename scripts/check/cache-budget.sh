#!/usr/bin/env bash
# The memory a backend keeps between statements is the budget's (core/cachebudget.h), and an error or a cancel must give it back:
#   - a part pin opened and given back in one function (sift_f2_pin_open, sift_f2_pin_open_uncached, sift_f2_scan_pin, into a variable or a field) is held by the resource owner
#     (sift_f2_pin_hold ... sift_f2_pin_unhold), or the PG_TRY that releases it in its PG_FINALLY or PG_CATCH is the very next statement: an error in between leaves the pin's count up for
#     the life of the backend, and its memory can never be evicted;
#   - a context a function hands to the budget (sift_cache_adopt_in, sift_cache_adopt, sift_cache_delete_context, sift_cache_resync_context) or makes there (sift_cache_create_context,
#     sift_cache_create_context_in), and any context a field or a file-scope static that the file hands to the budget holds in a file that uses the budget (sift_cache_*), is
#     reparented and deleted through it too (sift_cache_adopt_in, sift_cache_delete_context), never by MemoryContextSetParent or MemoryContextDelete, which the budget does not see.
#   The PG_TRY that guards a pin is the one right after the open, and the release is in its own PG_FINALLY or PG_CATCH (not in that of a PG_TRY inside it or after it).
# A site that cannot follow yet is FILE:FUNCTION in scripts/check/cache-budget.allow; fix the site, then drop its line.
#
#   scripts/check/cache-budget.sh            the tracked sources of src/
#   scripts/check/cache-budget.sh --selftest
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

# check ALLOW FILE...: the lines that break a rule, as FILE:LINE: text
check() {
	python3 -I - "$@" <<'PY'
import re, sys

allow = {l.strip() for l in open(sys.argv[1]) if l.strip() and not l.startswith('#')}
OPEN = re.compile(r'([\w.>-]+)\s*=\s*(sift_f2_pin_open|sift_f2_pin_open_uncached|sift_f2_scan_pin)\(')
CALL = re.compile(r'\b(?!sizeof\b|PG_TRY\b)[A-Za-z_]\w*\s*\(')
TRACKED = re.compile(r'\bsift_cache_(?:adopt_in|adopt|delete_context|resync_context)\(\s*([^,)]+?)\s*[,)]')
CREATED = re.compile(r'([\w.>-]+)\s*=\s*sift_cache_create_context(?:_in)?\(')
RAW = re.compile(r'\bMemoryContext(Delete|SetParent)\(\s*([^,)]+?)\s*(?:,\s*([^)]+?)\s*)?\)')
FUNC = re.compile(r'^(?:R3_FN\(\s*[^,]+,\s*(\w+)\s*,|(?:(?:static|extern|inline)\s+)*(?:(?:const|struct|enum)\s+)*[A-Za-z_]\w*(?:\s*\*+\s*|\s+)(\w+)\s*\(|(\w+)\()')
FIELD = re.compile(r'->|\.')
STATIC = re.compile(r'^static MemoryContext\s+([^;]+);')
bad = []

def func_name(line):
    m = FUNC.match(line)
    if not m or line.startswith(('if', 'for', 'while', 'switch', 'return', 'else', '#')):
        return None
    name = m.group(1) or m.group(2) or m.group(3)
    return None if name in ('if', 'for', 'while', 'switch', 'return', 'sizeof') else name

def function_of(lines, i):
    for j in range(i, -1, -1):
        m = FUNC.match(lines[j])
        if m:
            return m.group(1)
    return ''

def pin_unguarded(code, i, var):
    """whether the pin opened into var on line i is released in its function, but not in the PG_FINALLY or PG_CATCH of the PG_TRY right after the open (depth counts the PG_TRY
    blocks from it: 1 is its own, -1 once it ended)"""
    guarded, handler, released, own, depth = None, False, False, False, 0
    release = re.compile(r'\bsift_f2_pin_release\(\s*%s\s*\)' % re.escape(var))
    for j in range(i + 1, len(code)):
        if code[j].startswith('}'):
            break
        if guarded is None and 'PG_TRY()' in code[j]:
            guarded = True
        elif guarded is None and CALL.search(code[j]):
            guarded = False
        if guarded and depth >= 0:
            depth += 'PG_TRY()' in code[j]
            own = own or (depth == 1 and ('PG_FINALLY()' in code[j] or 'PG_CATCH()' in code[j]))
            if 'PG_END_TRY()' in code[j]:
                depth -= 1
                own, depth = (False, -1) if depth == 0 else (own, depth)
        if release.search(code[j]):
            released = True
            handler = handler or own
    return released and not (guarded and handler)

for path in sys.argv[2:]:
    raw = open(path, encoding='utf-8', errors='replace').read()
    if ('sift_f2_pin_open' not in raw and 'sift_f2_scan_pin' not in raw
            and 'sift_cache_' not in raw and 'MemoryContextDelete' not in raw
            and 'MemoryContextSetParent' not in raw):
        continue
    lines = raw.split('\n')
    code = [re.sub(r'/\*.*?\*/|//.*', '', l) if ('/*' in l or '//' in l) else l for l in lines]
    cache_file = 'sift_cache_' in raw and any('sift_cache_' in l for l in code)
    statics = {n.split('=')[0].strip() for m in (STATIC.match(l) for l in code) if m for n in m.group(1).split(',')}
    joined = '\n'.join(code) if cache_file else ''
    handed = (set(TRACKED.findall(joined)) | set(CREATED.findall(joined))) if cache_file else set()
    file_tracked = statics & handed
    tracked, func, cur_func = set(), None, ''
    for i, l in enumerate(code):
        m_fn = func_name(lines[i])
        if m_fn:
            cur_func = m_fn
        if 'sift_f2_pin_open' not in l and 'sift_f2_scan_pin' not in l and 'MemoryContext' not in l:
            continue
        where = '%s:%s' % (path, cur_func)
        if where in allow:
            continue
        if where != func:
            func, body = where, []
            start = i
            while start > 0 and not func_name(lines[start]):
                start -= 1
            for j in range(start, len(code)):
                body.append(code[j])
                if code[j].startswith('}'):
                    break
            body_s = '\n'.join(body)
            tracked = set(TRACKED.findall(body_s)) | set(CREATED.findall(body_s)) | file_tracked
        m = OPEN.search(l)
        if m and 'sift_f2_pin_hold(' not in l and pin_unguarded(code, i, m.group(1)):
            bad.append('%s:%d: a part pin opened and released here is not held: sift_f2_pin_hold() it (sift_f2_pin_unhold() gives it back), so that an error or a cancel '
                       'between the two releases it' % (path, i + 1))
        for kind, cx, parent in RAW.findall(l):
            budget = lambda c: c in tracked or (cache_file and FIELD.search(c) is not None)
            if budget(cx) or (kind == 'SetParent' and budget(parent)):
                bad.append('%s:%d: MemoryContext%s() of a context of the cache budget: use sift_cache_%s() (core/cachebudget.h), or the budget counts bytes that are gone or misses '
                           'bytes that came' % (path, i + 1, kind, 'delete_context' if kind == 'Delete' else 'adopt_in'))
print('\n'.join(bad))
PY
}

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d)
	trap 'rm -rf "$d"' EXIT
	: >"$d/none.allow"
	printf 'void\nf(void)\n{\n\tSiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, 1);\n\n\tuse(pin);\n\tsift_f2_pin_release(pin);\n}\n' >"$d/a.c"
	printf 'void\nf(void)\n{\n\tSiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);\n\tMemoryContext cx = sift_mem_allocset_create(x, "y");\n\n\tPG_TRY();\n\t{\n\t}\n\tPG_FINALLY();\n\t{\n\t\tsift_f2_pin_release(pin);\n\t}\n\tPG_END_TRY();\n}\n' >"$d/b.c"
	printf 'void\nf(void)\n{\n\tslot->cx = make();\n\tsift_cache_adopt_in(slot->cx, rp->cx);\n\tMemoryContextDelete(slot->cx);\n}\n' >"$d/c.c"
	printf 'void\nf(void)\n{\n\tcache_cx = sift_cache_create_context("x");\n\tMemoryContextSetParent(cx, cache_cx);\n}\n' >"$d/d.c"
	printf '%s\n' 'void' 'f(void)' '{' '	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, d, 1));' '' '	use(pin);' '	sift_f2_pin_unhold(pin);' '}' 'void' 'g(void)' '{' \
		'	SiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);' '	bool		found = false;' '' '	PG_TRY();' '	{' '		use(pin);' '	}' '	PG_FINALLY();' '	{' '		sift_f2_pin_release(pin);' '	}' \
		'	PG_END_TRY();' '}' 'void' 'h(void)' '{' '	p->pin = sift_f2_pin_open(rel, store, d, 1);' '	MemoryContextDelete(tmp);' '	sift_cache_adopt_in(slot->cx, rp->cx);' '	sift_cache_delete_context(slot->cx);' \
		'	/* MemoryContextDelete(slot->cx) */' '}' 'void' 'k(void)' '{' '	SiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, 1);' '' '	PG_TRY();' '	{' '		use(pin);' '	}' \
		'	PG_CATCH();' '	{' '		sift_f2_pin_release(pin);' '		PG_RE_THROW();' '	}' '	PG_END_TRY();' '	sift_f2_pin_release(pin);' '}' >"$d/ok.c"
	printf '%s\n' 'void' 'f(Scan *s)' '{' '	MemoryContextDelete(s->rowcx);' '}' >"$d/plain.c"
	printf 'void\nf(void)\n{\n\tMemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "x");\n\n\tMemoryContextDelete(cx);\n}\n' >"$d/e.c"
	printf 'void\nf(void)\n{\n\tSiftF2PartPin *pin = sift_f2_pin_open_uncached(rel, store, d, 1);\n\n\tuse(pin);\n\tsift_f2_pin_release(pin);\n}\n' >"$d/f.c"
	printf 'void\nf(void)\n{\n\tc->pin = sift_f2_pin_open(rel, store, d, 1);\n\n\tuse(c->pin);\n\tsift_f2_pin_release(c->pin);\n}\n' >"$d/g.c"
	printf '%s\n' 'void' 'f(void)' '{' '	SiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);' '' '	PG_TRY();' '	{' '		use(pin);' '		sift_f2_pin_release(pin);' '	}' '	PG_CATCH();' '	{' \
		'		PG_RE_THROW();' '	}' '	PG_END_TRY();' '}' >"$d/h.c"
	printf '%s\n' 'void' 'f(Snap *s)' '{' '	sift_cache_resync_context(s->cx);' '}' 'void' 'g(Snap *s)' '{' '	MemoryContextDelete(s->card_cx);' '}' >"$d/i.c"
	printf '%s\n' 'void' 'f(void)' '{' '	SiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);' '' '	PG_TRY();' '	{' '		use(pin);' '	}' '	PG_FINALLY();' '	{' '		note();' '	}' '	PG_END_TRY();' \
		'	PG_TRY();' '	{' '		more(pin);' '	}' '	PG_CATCH();' '	{' '		sift_f2_pin_release(pin);' '		PG_RE_THROW();' '	}' '	PG_END_TRY();' '}' >"$d/j.c"
	printf '%s\n' 'void' 'f(void)' '{' '	SiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);' '' '	PG_TRY();' '	{' '		PG_TRY();' '		{' '			use(pin);' '		}' '		PG_CATCH();' '		{' \
		'			sift_f2_pin_release(pin);' '			PG_RE_THROW();' '		}' '		PG_END_TRY();' '	}' '	PG_FINALLY();' '	{' '		note();' '	}' '	PG_END_TRY();' '}' >"$d/k.c"
	printf '%s\n' 'static MemoryContext memo_cx;' 'void' 'f(void)' '{' '	memo_cx = sift_cache_create_context("x");' '}' 'void' 'g(void)' '{' '	MemoryContextDelete(memo_cx);' '}' >"$d/l.c"
	printf '%s\n' 'static MemoryContext scratch_cx = NULL;' 'void' 'f(void)' '{' '	sift_cache_adopt_in(slot->cx, NULL);' '	MemoryContextDelete(scratch_cx);' '}' 'void' 'g(void)' '{' \
		'	SiftF2PartPin *pin = sift_f2_scan_pin(rel, d, 1);' '' '	PG_TRY();' '	{' '		PG_TRY();' '		{' '			use(pin);' '		}' '		PG_CATCH();' '		{' '			PG_RE_THROW();' '		}' \
		'		PG_END_TRY();' '	}' '	PG_FINALLY();' '	{' '		sift_f2_pin_release(pin);' '	}' '	PG_END_TRY();' '}' >"$d/statics.c"
	printf 'void\nf(void)\n{\n\tSiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, 1);\n\n\tuse(pin);\n\tsift_f2_pin_release(pin);\n}\n' >"$d/allowed.c"
	echo "$d/allowed.c:f" >"$d/one.allow"
	for f in a b c d e f g h i j k l; do
		[[ -n $(check "$d/none.allow" "$d/$f.c") ]] || { echo "check-cache-budget: selftest: $f.c passed"; exit 1; }
	done
	for f in ok plain statics; do
		[[ -z $(check "$d/none.allow" "$d/$f.c") ]] || { echo "check-cache-budget: selftest: a clean file was reported:"; check "$d/none.allow" "$d/$f.c"; exit 1; }
	done
	[[ -z $(check "$d/one.allow" "$d/allowed.c") ]] || { echo "check-cache-budget: selftest: an allowed site was reported"; exit 1; }
	echo "check-cache-budget: selftest ok"
	exit 0
fi

cd "$(dirname "$0")/../.."
mapfile -t files < <(git ls-files 'src/*.c' 'postgres/*.c' ':!src/core/cachebudget.c')
bad=$(check scripts/check/cache-budget.allow "${files[@]}")
[[ -z $bad ]] || { echo "check-cache-budget:"; echo "$bad"; exit 1; }
echo "check-cache-budget: ok, ${#files[@]} files"
