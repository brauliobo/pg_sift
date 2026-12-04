#!/usr/bin/env bash
# The memory a backend keeps between statements is the budget's (core/cachebudget.h), and an error or a cancel must give it back:
#   - a part pin opened and given back in one function (sift_f2_pin_open, sift_f2_scan_pin) is held by the resource owner (sift_f2_pin_hold ... sift_f2_pin_unhold), or the PG_TRY that
#     releases it is the very next statement: an error in between leaves the pin's count up for the life of the backend, and its memory can never be evicted;
#   - a context a function hands to the budget (sift_cache_adopt_in, sift_cache_adopt, sift_cache_delete_context, sift_cache_resync_context) or makes there (sift_cache_create_context) is
#     reparented and deleted by that function through it too (sift_cache_adopt_in, sift_cache_delete_context), never by MemoryContextSetParent or MemoryContextDelete, which the budget does not see.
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
OPEN = re.compile(r'\b(\w+)\s*=\s*(sift_f2_pin_open|sift_f2_scan_pin)\(')
CALL = re.compile(r'\b(?!sizeof\b|PG_TRY\b)[A-Za-z_]\w*\s*\(')
TRACKED = re.compile(r'\bsift_cache_(?:adopt_in|adopt|delete_context|resync_context)\(\s*([^,)]+?)\s*[,)]')
CREATED = re.compile(r'([\w.>-]+)\s*=\s*sift_cache_create_context\(')
RAW = re.compile(r'\bMemoryContext(Delete|SetParent)\(\s*([^,)]+?)\s*(?:,\s*([^)]+?)\s*)?\)')
FUNC = re.compile(r'^(\w+)\(')
bad = []

def function_of(lines, i):
    for j in range(i, -1, -1):
        m = FUNC.match(lines[j])
        if m:
            return m.group(1)
    return ''

for path in sys.argv[2:]:
    lines = open(path, encoding='utf-8', errors='replace').read().split('\n')
    code = [re.sub(r'/\*.*?\*/|//.*', '', l) for l in lines]
    tracked, func = set(), None
    for i, l in enumerate(code):
        where = '%s:%s' % (path, function_of(lines, i))
        if where != func:
            func, body = where, []
            for j in range(i, len(code)):
                body.append(code[j])
                if code[j].startswith('}'):
                    break
            tracked = set(TRACKED.findall('\n'.join(body))) | set(CREATED.findall('\n'.join(body)))
        m = OPEN.search(l)
        if m and 'sift_f2_pin_hold(' not in l and where not in allow:
            var, guarded = m.group(1), None
            for j in range(i + 1, len(code)):
                if code[j].startswith('}'):
                    break
                if guarded is None and 'PG_TRY()' in code[j]:
                    guarded = True
                elif guarded is None and CALL.search(code[j]):
                    guarded = False
                if re.search(r'\bsift_f2_pin_release\(\s*%s\s*\)' % re.escape(var), code[j]):
                    if not guarded:
                        bad.append('%s:%d: a part pin opened and released here is not held: sift_f2_pin_hold() it (sift_f2_pin_unhold() gives it back), so that an error or a cancel '
                                   'between the two releases it' % (path, i + 1))
                    break
        for kind, cx, parent in RAW.findall(l):
            if where in allow:
                continue
            if cx in tracked or (kind == 'SetParent' and parent in tracked):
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
		'	/* MemoryContextDelete(slot->cx) */' '}' >"$d/ok.c"
	printf 'void\nf(void)\n{\n\tSiftF2PartPin *pin = sift_f2_pin_open(rel, store, d, 1);\n\n\tuse(pin);\n\tsift_f2_pin_release(pin);\n}\n' >"$d/allowed.c"
	echo "$d/allowed.c:f" >"$d/one.allow"
	for f in a b c d; do
		[[ -n $(check "$d/none.allow" "$d/$f.c") ]] || { echo "check-cache-budget: selftest: $f.c passed"; exit 1; }
	done
	[[ -z $(check "$d/none.allow" "$d/ok.c") ]] || { echo "check-cache-budget: selftest: a clean file was reported:"; check "$d/none.allow" "$d/ok.c"; exit 1; }
	[[ -z $(check "$d/one.allow" "$d/allowed.c") ]] || { echo "check-cache-budget: selftest: an allowed site was reported"; exit 1; }
	echo "check-cache-budget: selftest ok"
	exit 0
fi

cd "$(dirname "$0")/../.."
mapfile -t files < <(git ls-files 'src/*.c' ':!src/core/cachebudget.c')
bad=$(check scripts/check/cache-budget.allow "${files[@]}")
[[ -z $bad ]] || { echo "check-cache-budget:"; echo "$bad"; exit 1; }
echo "check-cache-budget: ok, ${#files[@]} files"
