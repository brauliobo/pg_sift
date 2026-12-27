#!/usr/bin/env bash
# The refusal registry (src/agg/planning.h): the slug table of docs/ARCHITECTURE.md is generated from it, and the planner sources are
# checked against it. Needs python3, no PostgreSQL.
#
#   scripts/gen/refusals.sh           write the generated blocks (between <!-- refusals:start --> and <!-- refusals:end -->)
#   scripts/gen/refusals.sh --check   check the sources and that the blocks are the generated ones (lint)
#
# The checks fail when
#   - a `return false` in a planner file must call `agg_refuse*`, follow an `agg_refused*` or `sift_agg_arm_refused_*` call,
#     or have an allowance explaining why the function names no refusal (for example, a shape predicate or a walker).
#   - scripts/gen/refusals.allow lists a function that has no such `return false` any more (or does not exist),
#   - a slug of the table has no site (agg_refuse*, agg_refused*, agg_report, or AGG_REFUSE_<ID> in refuse.c) in the aggregate or derived planners, except `other`.
set -euo pipefail

cd "$(dirname "$0")/../.."
mode=${1:-write}
[[ $mode == write || $mode == --check ]] || { echo "usage: $0 [--check]" >&2; exit 2; }
exec python3 -I - "$mode" <<'PY'
import glob
import os
import re
import sys
sys.dont_write_bytecode = True
sys.path.insert(0, 'scripts/gen')
from lib import errors, esc, exit_on_errors, read

mode = sys.argv[1]


# ---- the table ----
slugs = []     # (ID, slug, sentence, limit, by_design, action)
for m in re.finditer(r'^\tX\((\w+), "([a-z_]+)", "((?:[^"\\]|\\.)*)", ([01]), ([01]), "((?:[^"\\]|\\.)*)"\)', read('postgres/include/agg/planning.h'), re.M):
    slugs.append((m.group(1), m.group(2), m.group(3), m.group(4) == '1', m.group(5) == '1', m.group(6)))
if not slugs:
    sys.exit('gen-refusals: no row found in the SIFT_AGG_REFUSALS table of postgres/include/agg/planning.h')


def block():
    rows = ['| Slug | Class | Reason | Action |', '|---|---|---|---|']
    for _, slug, text, limit, by_design, action in slugs:
        cls = ('limit' if limit else 'semantic') + (' (by design)' if by_design else '')
        rows.append('| `%s` | %s | %s | %s |' % (slug, cls, esc(text.replace('\\"', '"')), esc(action.replace('\\"', '"'))))
    return '\n'.join(rows)


# ---- the sources ----
allow = {}      # (file, function) -> reason
for n, line in enumerate(read('scripts/gen/refusals.allow').split('\n'), 1):
    line = line.strip()
    if not line or line.startswith('#'):
        continue
    m = re.match(r'(\S+\.c):\s+([\w ]+?)\s+#\s*(\S.*)$', line)
    if not m:
        errors.append('scripts/gen/refusals.allow:%d: expected "file.c: function function # reason"' % n)
        continue
    for fn in m.group(2).split():
        if (m.group(1), fn) in allow:
            errors.append('scripts/gen/refusals.allow:%d: %s %s listed twice' % (n, m.group(1), fn))
        allow[(m.group(1), fn)] = m.group(3)

seen = set()
# the folders of src/agg/ hold the planner files that were split (cost, from, expr, plan ...); NO_REFUSAL_DIRS hold the code of the scan itself and the passes that rewrite a query before it is planned (flat), which name no refusal
NO_REFUSAL_DIRS = {'ht', 'par', 'vk', 'kern', 'hybrid', 'gpu', 'vexpr', 'group'}
NO_REFUSAL_FILES = {'adaptive_test.c', 'approx.c', 'filter_adapt.c', 'refuse.c', 'sip.c', 'sip_test.c', 'stats.c', 'stream_exec.c', 'stream_test.c', 'window.c', 'window_test.c', 'topn/tourn.c', 'gpu.c', 'vet.c', 'expr/num.c', 'first/first.c', 'gen/sort.c', 'join/asof_run.c', 'join/grace.c', 'win/par.c', 'win/partsort.c'}
TEST_FILE = re.compile(r'(^|/)(test\.c|[^/]*_test[^/]*\.[ch])$')
folders = [d for d in glob.glob('src/agg/*/') if os.path.basename(d.rstrip('/')) not in NO_REFUSAL_DIRS]
for path in sorted(f for f in glob.glob('src/agg/*.c') + [f for d in folders for f in glob.glob(d + '**/*.c', recursive=True)] if f[len('src/agg/'):] not in NO_REFUSAL_FILES and not TEST_FILE.search(f)):
    lines = read(path).split('\n')
    name = path[len('src/agg/'):]
    fn = None
    for i, l in enumerate(lines):
        m = re.match(r'^(\w+)\(', l)
        if m and m.group(1) not in {'StaticAssertDecl', 'SIFT_CSCAN_CREATE_STATE'} and i > 0 and lines[i - 1].strip() and not lines[i - 1].startswith(('\t', ' ', '#', '/', '*')):
            fn = m.group(1)
        else:
            m2 = re.match(r'^(?:static\s+)?(?:inline\s+)?(?:const\s+)?[A-Za-z_][\w\s\*]*?\b([A-Za-z_]\w*)\s*\(', l)
            if m2 and not l.startswith(('\t', ' ', '#', '/', '*', 'typedef ', 'extern ', 'return ', 'if ', 'if(', 'for ', 'for(', 'while ', 'while(', 'switch ', 'switch(', 'else')) and m2.group(1) not in {'StaticAssertDecl', 'SIFT_CSCAN_CREATE_STATE', 'if', 'for', 'while', 'switch', 'return', 'sizeof'} and not re.search(r'\)\s*;\s*$', l) and '=' not in l.split('(', 1)[0]:
                fn = m2.group(1)
        if not re.search(r'\breturn\s+false\b', l) or re.match(r'\s*(/\*|\*|//)', l):
            continue
        j = i - 1
        while j >= 0 and not lines[j].strip():
            j -= 1
        if 'agg_refus' in l or (j >= 0 and lines[j].lstrip().startswith(('agg_refused', 'sift_agg_arm_refused_'))):
            continue
        if (name, fn) in allow:
            seen.add((name, fn))
        else:
            errors.append('%s:%d: `return false` in %s() names no refusal: use agg_refuse*(SLUG) or agg_refused*(SLUG) before it, or list the function in scripts/gen/refusals.allow' % (path, i + 1, fn))
for key in sorted(set(allow) - seen):
    errors.append('scripts/gen/refusals.allow: %s %s() has no unnamed `return false` (remove it)' % key)

used = set()
used_slugs = set()
reporters = ['src/agg/**/*.c', 'src/col/f2/agg/**/*.c', 'src/col/f2/derived/*.c', 'postgres/**/*.c']
for path in [p for pattern in reporters for p in glob.glob(pattern, recursive=True)]:
    used.update(re.findall(r'\bagg_(?:refuse|refused|refuse_note|report)\w*\(\s*(?:"[^"]*",\s*)?(?:AGG_REFUSE_)?([A-Z_]+)', read(path)))
    used.update(re.findall(r'\bAGG_REFUSE_([A-Z_]+)', read(path)))
for path in [p for pattern in ('rust/crates/sift-pg-agg-plan/src/plan/**/*.rs', 'rust/crates/sift-plan-ir/src/**/*.rs', 'rust/crates/sift-planner/src/**/*.rs') for p in glob.glob(pattern, recursive=True)]:
    used_slugs.update(re.findall(r'\bslug:\s*c?"([a-z_]+)"', read(path)))
for id_, slug, _, _, _, _ in slugs:
    if id_ != 'OTHER' and id_ not in used and slug not in used_slugs:
        errors.append('src/agg/planning.h: the slug %s has no site in src/agg' % slug)

# ---- the EXPLAIN labels: every label the library raises is named in a document (README.md or docs/, but not the results, the perf notes and the release notes) ----
labels = set()
for path in glob.glob('include/**/*.[ch]', recursive=True) + glob.glob('postgres/**/*.[ch]', recursive=True):
    if TEST_FILE.search(path):
        continue
    labels.update(re.findall(r'\bExplainProperty(?:Integer|Text|Float|Bool|Unit|Bytes)?\(\s*"([^"]+)"', read(path)))
    labels.update(re.findall(r'\bsift_explain_(?:begin\([^,]+,[^,]+|int\([^,]+|ms\([^,]+),\s*"([^"]+)"', read(path)))
docs = read('README.md')
for d, _, fs in os.walk('docs'):
    if re.match(r'docs/(results|perf|releases)', d):
        continue
    for f in fs:
        if f.endswith('.md'):
            docs += read(os.path.join(d, f))
for label in sorted(labels):
    if label not in docs:
        errors.append('src/: the EXPLAIN label "%s" is named in no document (add it to docs/ARCHITECTURE.md)' % label)

# ---- the generated blocks ----
START, END = '<!-- refusals:start -->', '<!-- refusals:end -->'
DOCS = ['docs/ARCHITECTURE.md']
for doc in DOCS:
    text = read(doc)
    m = re.search(re.escape(START) + r'\n(?:.*?\n)?' + re.escape(END), text, re.S)
    if not m:
        errors.append('%s: no %s .. %s block' % (doc, START, END))
        continue
    new = text[:m.start()] + START + '\n' + block() + '\n' + END + text[m.end():]
    if new != text:
        if mode == '--check':
            errors.append('%s: the refusals block is not the generated one (scripts/gen/refusals.sh)' % doc)
        else:
            with open(doc, 'w', encoding='utf-8') as f:
                f.write(new)

exit_on_errors()
print('refusals: ok, %d slugs (%d limits), %d functions that name none' % (len(slugs), sum(1 for s in slugs if s[3]), len(allow)))
PY
