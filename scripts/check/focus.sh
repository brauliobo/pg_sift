#!/usr/bin/env bash
# The focus tables name functions that exist (needs no PostgreSQL and no build): every FILE:FUNCTION of scripts/focus/*.tsv and every FILE of
# scripts/ci/focus-pins.tsv must be a file of src/ (or the old name of a split file) that defines the function, or a file that scripts/ci/moved-sources.tsv says was split into a folder that does,
# and the row of a test that builds an index or table of the extension (USING sift...) names at least one function (an empty row never selects its test).
# A function that moved to another file makes `scripts/ci.sh affected --focus` run no test for a change of its new place; the fix is
# `scripts/ci/focus-gen.sh NAME...` for the rows named (no names: the whole table). A function that no file defines is not told: a macro may make its name
# (gcov names the generated functions), so a renamed or removed one is found only when the table is made again. A header is not asked where its functions are
# (a template header's functions are defined in the files that include it).
#
#   scripts/check/focus.sh [--selftest]
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I - "$REPO" "${1:-}" <<'PY'
import glob, os, re, sys, tempfile

repo, mode = sys.argv[1], sys.argv[2]
cache = {}


RE_DEFINE = re.compile(r"#\s*define\s+(\w+)")
RE_PG_INFO = re.compile(r"PG_FUNCTION_INFO_V1\((\w+)\)")
RE_MACRO_FN = re.compile(r"[A-Z][A-Z0-9_]+\((?:\s*(?:static|extern)?\s*,)?\s*(\w+)\b")
RE_WORD_PAREN = re.compile(r"\w+\s*\(")
RE_END_BRACE = re.compile(r"[;{]")
RE_FN_NAME = re.compile(r"[^(]*?(\w+)\s*\(")
RE_USING_SIFT = re.compile(r"\bUSING\s+sift", re.I)


def parse(path):
    """(the functions a file defines,), None for a file that is not there"""
    if path not in cache:
        cache[path] = None
        if os.path.isfile(path):
            names, text = set(), open(path, encoding="utf-8", errors="replace").read()
            head = ""
            for line in text.split("\n"):
                if line and line[0] in " \t}/*":
                    if head:
                        head += line
                    continue
                if line and line[0] == "#":
                    m = RE_DEFINE.match(line)
                    if m:
                        names.add(m.group(1))
                    head = ""
                    continue
                if line and line[0] == "P":
                    m = RE_PG_INFO.match(line)
                    if m:
                        names.add("pg_finfo_" + m.group(1))
                m = RE_MACRO_FN.match(line)
                if m:
                    names.add(m.group(1))
                head = line if RE_WORD_PAREN.match(line) or not head else head + " " + line
                end = RE_END_BRACE.search(head)
                if end:
                    # a definition reaches its brace before any semicolon: the name is the last word before the first parenthesis
                    m = RE_FN_NAME.match(head) if end.group() == "{" else None
                    if m:
                        names.add(m.group(1))
                    head = ""
            cache[path] = (names,)
    return cache[path]


def canonical(base, text):
    row, _, tokens = text.partition("\t")
    return row == ("=hot" if base == "_hot.tsv" else base[:-4]) and text == row + "\t" + " ".join(sorted(set(tokens.split()))) + "\n"


def builds_sift(row):
    """does the test create an object of the extension's access methods: its row cannot be empty"""
    path = "test/sql/%s.sql" % row
    return os.path.isfile(path) and RE_USING_SIFT.search(open(path, encoding="utf-8").read()) is not None


def check(root, tables, pins, moved):
    os.chdir(root)
    cache.clear()
    glob_cache = {}
    moves = [l.rstrip("\n").split("\t") for l in open(moved) if l.strip() and not l.startswith("#")]
    renamed = {row[1]: row[0] for row in moves if len(row) == 2}
    splits = [row for row in moves if len(row) == 3]
    retired_path = os.path.join(root, "scripts", "check", "retired-c-sources.list")
    retired = (
        {l.strip() for l in open(retired_path, encoding="utf-8") if l.strip() and not l.startswith("#")}
        if os.path.isfile(retired_path)
        else set()
    )
    defined = {}

    def resolve_path(p):
        if os.path.isfile(p):
            return p
        if p.startswith("src/"):
            rel = p[4:]
            for cand in ("include/" + rel, "postgres/include/" + rel, "postgres/" + rel):
                if os.path.isfile(cand):
                    return cand
        return p

    def where(fn):
        if not defined:
            for pat in ("src/**/*.[ch]", "include/**/*.[ch]", "postgres/**/*.[ch]"):
                for p in glob.glob(pat, recursive=True):
                    for n in parse(p)[0]:
                        defined.setdefault(n, p)
        return defined.get(fn)

    def in_split(path, fn):
        for new, old, pre in splits:
            if old != path:
                continue
            if "=" in pre:
                before, after = pre.split("=", 1)
                if fn == before and parse(new) and after in parse(new)[0]:
                    return True
                continue
            names = {fn, pre + fn} | ({fn[len(pre):]} if pre and fn.startswith(pre) else set())
            if new not in glob_cache:
                glob_cache[new] = glob.glob(new + "**/*.[ch]", recursive=True) if new.endswith("/") else glob.glob(new)
            if any(names & parse(p)[0] for p in glob_cache[new]):
                return True
        return False

    bad = {}
    for table in tables:
        text = open(table, encoding="utf-8", newline="").read()
        name = os.path.relpath(table, os.path.join(root, "scripts", "focus"))
        if not canonical(name, text):
            bad.setdefault((name, "row", "is not one LF-ended line NAME<TAB>tokens, sorted and unique, as scripts/ci/focus-merge.py writes it"), set()).add(text.partition("\t")[0])
        row, _, tokens = text.rstrip("\n").partition("\t")
        if not tokens.split() and builds_sift(row):
            bad.setdefault((name, "empty", "names no function: `affected --focus` never runs the test"), set()).add(row)
        for token in tokens.split():
            path, _, fn = token.partition(":")
            orig_path = path
            path = renamed.get(path, path)
            if orig_path.endswith(".c") and (orig_path in retired or path in retired):
                continue
            got = parse(resolve_path(path))
            if not fn and got or got and fn in got[0] or fn and in_split(path, fn):
                continue
            elif got is None:
                why = "is not a file of src/"
            elif where(fn) and not path.endswith(".h"):
                why = "is defined in " + where(fn)
            else:
                continue
            bad.setdefault((name, token, why), set()).add(row)
    for pin in pins:
        for line in open(pin, encoding="utf-8"):
            path = line.split("\t")[0]
            if line.strip() and not line.startswith("#") and parse(renamed.get(path, path)) is None and path not in [r[1] for r in splits]:
                bad.setdefault((os.path.basename(pin), path, "is not a file of src/"), set()).add("")
    ctx = set()
    for f in glob.glob("test/expected/**/*.out", recursive=True):
        name = os.path.relpath(f, "test/expected")[:-4]
        if "CONTEXT:  sift " in open(f, encoding="utf-8").read():
            ctx.add(name if os.path.exists("test/sql/%s.sql" % name) else re.sub(r"_\d+$", "", name))
    if ctx:
        scope = {f for l in open("scripts/check/errctx.tsv") if not l.startswith("#") for f in l.split("\t")[1].split() if f.startswith("src/")}
        pinned = {}
        for l in open(pins[0], encoding="utf-8"):
            if l.strip() and not l.startswith("#"):
                pinned.setdefault(l.split("\t")[0], set()).update(l.split("\t")[1].split())
        pg_h = "postgres/include/core/pg.h" if os.path.isfile("postgres/include/core/pg.h") else "src/core/pg.h"
        for f in sorted({pg_h} | scope):
            for t in sorted(ctx - pinned.get(f, set())):
                bad.setdefault((os.path.basename(pins[0]), f, "does not name a test whose expected output has a sift CONTEXT line"), set()).add(t)
    return bad


def run(root):
    j = lambda *p: os.path.join(root, *p)
    return check(root, sorted(glob.glob(j("scripts", "focus", "**", "*.tsv"), recursive=True)), [j("scripts", "ci", "focus-pins.tsv")], j("scripts", "ci", "moved-sources.tsv"))


if mode == "--selftest":
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(d + "/src/a/split")
        os.makedirs(d + "/scripts/focus/a/b")
        os.makedirs(d + "/scripts/ci")
        open(d + "/src/a/one.c", "w").write("static int\nkept(void)\n{\n\treturn 1;\n}\n#define PASTE(n) int f_##n(void) { return 0; }\n")
        open(d + "/src/a/two.c", "w").write("int\nmoved_here(void)\n{\n\treturn 1;\n}\nPG_FUNCTION_INFO_F1(sift_x);\n")
        open(d + "/src/a/split/in.c", "w").write("int\nsplit_fn(void)\n{\n\treturn 1;\n}\n")
        open(d + "/scripts/ci/moved-sources.tsv", "w").write("src/a/one.c\tsrc/a/moved.c\n"
                                                         "src/a/split/\tsrc/a/old.c\t\n"
                                                         "src/a/two.c\tsrc/a/old.c\t\n"
                                                         "src/a/one.c\tsrc/a/old.c\tformer=kept\n")
        open(d + "/scripts/ci/focus-pins.tsv", "w").write("# pins\nsrc/a/gone.c\tt1\n")
        open(d + "/scripts/focus/t1.tsv", "w").write("t1\tsrc/a/moved.c:kept src/a/old.c:former src/a/old.c:moved_here src/a/old.c:split_fn src/a/one.c:f_made src/a/one.c:kept src/a/two.c:pg_finfo_sift_x\n")
        open(d + "/scripts/focus/t2.tsv", "w").write("t2\tsrc/a/missing.c:kept src/a/one.c:moved_here src/a/two.c:renamed\n")
        open(d + "/scripts/focus/t3.tsv", "w").write("t3\tsrc/a/two.c:b src/a/one.c:a\n")
        open(d + "/scripts/focus/t4.tsv", "w").write("t4\tsrc/a/one.c:a")
        open(d + "/scripts/focus/a/b/t5.tsv", "w").write("a/b/t5\tsrc/a/one.c:kept\n")
        open(d + "/scripts/focus/a/t6.tsv", "w").write("t6\tsrc/a/one.c:kept\n")
        open(d + "/scripts/focus/t7.tsv", "w").write("t7\t\n")
        open(d + "/scripts/focus/t8.tsv", "w").write("t8\t\n")
        os.makedirs(d + "/test/sql")
        open(d + "/test/sql/t7.sql", "w").write("CREATE INDEX i ON t USING sift_col (a);\n")
        open(d + "/test/sql/t8.sql", "w").write("SELECT 1;\n")
        os.makedirs(d + "/scripts/check")
        open(d + "/scripts/check/retired-c-sources.list", "w").write("src/a/retired.c\nsrc/a/old.h\n")
        open(d + "/scripts/focus/t9.tsv", "w").write("t9\tsrc/a/old.h:deleted src/a/retired.c:kept\n")
        found = run(d)
        got = {(t, w) for (_, t, w) in found}
        assert {f for (f, t, _) in found if t == "row"} == {"t3.tsv", "t4.tsv", "a/t6.tsv"}, "the rows to write differently are t3 (unsorted), t4 (no LF) and t6 (not named after its folder)"
        assert {f for (f, t, _) in found if t == "empty"} == {"t7.tsv"}, "the empty row told is t7's (it builds a sift index), not t8's"
        want = {("src/a/old.h:deleted", "is not a file of src/"),
                ("src/a/one.c:moved_here", "is defined in src/a/two.c"), ("src/a/missing.c:kept", "is not a file of src/"), ("src/a/gone.c", "is not a file of src/"),
                ("empty", "names no function: `affected --focus` never runs the test"), ("row", "is not one LF-ended line NAME<TAB>tokens, sorted and unique, as scripts/ci/focus-merge.py writes it")}
        if got != want:
            print("check-focus: selftest: got %s, want %s" % (sorted(got), sorted(want)), file=sys.stderr)
            sys.exit(1)
    print("check-focus: selftest ok: a moved function, a missing file, an empty row of a test that builds a sift index and a row that scripts/ci/focus-merge.py would write differently are told; split files, macro names, declarations and PG_FUNCTION_INFO_V1 are not")
    sys.exit(0)

bad = run(repo)
for (table, token, why), rows in sorted(bad.items()):
    print("check-focus: %s: %s %s (rows: %s%s)" % (table, token, why, " ".join(sorted(rows)[:3]), " ..." if len(rows) > 3 else ""), file=sys.stderr)
if bad:
    print("check-focus: %d stale reference(s): scripts/ci/focus-gen.sh NAME... makes the rows again" % len(bad), file=sys.stderr)
    sys.exit(1)
print("check-focus: ok, %d rows" % sum(1 for t in glob.glob(repo + "/scripts/focus/**/*.tsv", recursive=True) for _ in open(t)))
PY
