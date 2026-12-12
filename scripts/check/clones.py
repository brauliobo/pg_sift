#!/usr/bin/env python3
"""Duplicated C code in src/: type-2 clones (the same tokens once identifiers and literals are normalized) of at
least WINDOW tokens over at least MIN_LINES lines, counted per file against scripts/check/clones.baseline. A file
over its row copies code: extract the shared code into one helper. A file under its row lowers the row
(--update-baseline, which never raises one). Periodic runs (tables, enum and field lists) are no clones.

  scripts/check/clones.py                    the gate
  scripts/check/clones.py --update-baseline  lower the rows to the tree (fails while a file is over its row)
  scripts/check/clones.py --report FILE      the clone families by lines a shared helper would save, as Markdown
  scripts/check/clones.py --selftest
"""

import argparse
from collections import defaultdict
from multiprocessing import Pool
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

WINDOW = 50
MIN_LINES = 8
MAX_PERIOD = WINDOW // 2
PERIODIC = 0.8
FUNC_MIN = 40
BASELINE = "scripts/check/clones.baseline"
BASELINE_VERSION = "# clones baseline v1"
AREAS = ("core", "col", "agg", "table", "bm25")

KEYWORDS = """auto break case char const continue default do double else enum extern float for goto if inline int long
register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while _Bool bool
true false NULL""".split()
OPERATORS = "-> ++ -- <<= >>= << >> <= >= == != += -= *= /= %= &= |= ^= && || ...".split()
CODE = {word: chr(0x100 + i) for i, word in enumerate(KEYWORDS + OPERATORS)}
TOKEN = re.compile(r"""(?P<c>/\*.*?\*/|//[^\n]*)|(?P<p>^[ \t]*\#(?:[^\n\\]|\\.)*)|(?P<s>"(?:[^"\\\n]|\\.)*")
    |(?P<q>'(?:[^'\\\n]|\\.)*')|(?P<i>[A-Za-z_]\w*)|(?P<n>\.?\d(?:[eEpP][+-]|[\w.])*)
    |(?P<o>->|\+\+|--|<<=?|>>=?|[<>=!+\-*/%&|^]=|&&|\|\||\.\.\.)|(?P<l>\n)|(?P<x>\S)""", re.S | re.M | re.X)


class Source:
    """A file as normalized tokens (one character each), their lines and words, and the first token of each line."""

    def __init__(self, path, text):
        self.path, norm, self.lines, self.words, self.anchors = path, [], [], [], []
        line = 1
        for m in TOKEN.finditer(text):
            kind, word = m.lastgroup, m.group()
            if kind == "l":
                line += 1
                continue
            if kind in ("c", "p"):
                line += word.count("\n")
                continue
            if not self.lines or self.lines[-1] != line:
                self.anchors.append(len(norm))
            norm.append(CODE.get(word, "i") if kind == "i" else CODE[word] if kind == "o" else
                        kind if kind in "sqn" else word)
            self.lines.append(line)
            self.words.append(word)
        self.norm = "".join(norm)

    def span(self, start, end):
        return self.lines[start], self.lines[end - 1]

    def functions(self):
        """(name, first token, end token) of each top-level brace block that follows a parameter list."""
        depth, found, start = 0, [], None
        for i, c in enumerate(self.norm):
            if c == "{":
                if depth == 0 and i and self.norm[i - 1] == ")":
                    start = i
                depth += 1
            elif c == "}" and depth:
                depth -= 1
                if depth == 0 and start is not None:
                    found.append((self.name_before(start - 1), start, i + 1))
                    start = None
            elif depth == 0 and c == ";":
                start = None
        return found

    def name_before(self, close):
        level = 0
        for i in range(close, -1, -1):
            level += {")": 1, "(": -1}.get(self.norm[i], 0)
            if level == 0:
                return self.words[i - 1] if i else "?"
        return "?"


def lex(args):
    tree, path = args
    return Source(path, (tree / path).read_text(encoding="utf-8", errors="replace"))


def sources(tree):
    out = subprocess.run(["git", "-C", str(tree), "ls-files", "-co", "--exclude-standard", "--", "src/*.c", "src/*.h"],
                         check=True, capture_output=True, text=True).stdout.split()
    with Pool(min(8, os.cpu_count() or 1)) as pool:
        return pool.map(lex, [(tree, path) for path in sorted(set(out))], chunksize=16)


def periodic(window):
    """a window that mostly repeats itself at a short lag: a table, an enum or a list of fields"""
    return any(sum(x == y for x, y in zip(window, window[p:])) >= PERIODIC * (len(window) - p)
               for p in range(1, MAX_PERIOD + 1))


def clone_groups(files):
    """[(file index, first token), ...] of each window of WINDOW tokens that starts a line inside a function body, ends
    in it and occurs twice or more: declarations (structs, enums, prototypes) are no code a helper can share."""
    groups = defaultdict(list)
    for fi, src in enumerate(files):
        bodies = iter(src.functions())
        body = next(bodies, None)
        for a in src.anchors:
            while body and body[2] < a + WINDOW:
                body = next(bodies, None)
            if body and body[1] < a:
                groups[src.norm[a:a + WINDOW]].append((fi, a))
    return [occ for window, occ in groups.items() if len(occ) > 1 and not periodic(window)]


class Clones:
    """The duplicated regions of each file: runs of overlapping clone windows that span MIN_LINES lines or more."""

    def __init__(self, files):
        self.files, self.groups = files, clone_groups(files)
        hits = defaultdict(list)
        for gi, occ in enumerate(self.groups):
            for fi, a in occ:
                hits[fi].append((a, gi))
        self.regions = {}
        for fi, starts in hits.items():
            run = None
            for a, gi in sorted(starts):
                if run and a < run[1]:
                    run[1] = a + WINDOW
                    run[2].append(gi)
                else:
                    run = [a, a + WINDOW, [gi]]
                    self.regions.setdefault(fi, []).append(run)
            self.regions[fi] = [r for r in self.regions[fi] if self.lines(fi, r) >= MIN_LINES]

    def lines(self, fi, region):
        return len(set(self.files[fi].lines[region[0]:region[1]]))

    def counts(self):
        return {self.files[fi].path: sum(self.lines(fi, r) for r in regions)
                for fi, regions in self.regions.items() if regions}

    def where_lines(self, fi, region):
        return "%d-%d" % self.files[fi].span(region[0], region[1])

    def where(self, fi, a):
        for r in self.regions.get(fi, ()):
            if r[0] <= a < r[1]:
                return r
        return None

    def partner(self, fi, region):
        """file:first-last of another copy of the region's first window"""
        for gi in region[2]:
            for fj, b in self.groups[gi]:
                if not (fj == fi and region[0] <= b < region[1]) and self.where(fj, b):
                    lo, hi = self.files[fj].span(b, b + WINDOW)
                    return f"{self.files[fj].path}:{lo}-{hi}"
        return "?"

    def families(self):
        """the regions that share half the windows of the smaller one, joined, largest saving first:
        [(lines saved, [(file index, region), ...]), ...]"""
        parent = {}

        def find(x):
            while parent.setdefault(x, x) != x:
                parent[x] = parent[parent[x]]
                x = parent[x]
            return x

        windows, shared = defaultdict(int), defaultdict(int)
        for occ in self.groups:
            keys = sorted({(fi, r[0]) for fi, a in occ if (r := self.where(fi, a))})
            for k in keys:
                windows[k] += 1
            for i, k in enumerate(keys):
                for m in keys[i + 1:]:
                    shared[(k, m)] += 1
        for (k, m), n in shared.items():
            if 2 * n >= min(windows[k], windows[m]):
                parent[find(m)] = find(k)
        members = defaultdict(list)
        for fi, regions in self.regions.items():
            for r in regions:
                members[find((fi, r[0]))].append((fi, r))
        out = []
        for group in members.values():
            if len(group) > 1:
                sizes = [self.lines(fi, r) for fi, r in group]
                out.append((sum(sizes) - max(sizes), sorted(group, key=lambda m: (self.files[m[0]].path, m[1][0]))))
        return sorted(out, key=lambda f: (-f[0], self.files[f[1][0][0]].path))


def substitutions(a, sa, b, sb, n=None, limit=8):
    """the words that differ where two aligned token runs are equal once normalized (the first n tokens, or as far as
    they are equal both ways)"""
    while n is None and sa and sb and a.norm[sa - 1] == b.norm[sb - 1]:
        sa, sb = sa - 1, sb - 1
    diff, end = {}, sa + (n or len(a.norm))
    while sa < min(end, len(a.norm)) and sb < len(b.norm) and a.norm[sa] == b.norm[sb]:
        if a.words[sa] != b.words[sb]:
            diff[(a.words[sa], b.words[sb])] = diff.get((a.words[sa], b.words[sb]), 0) + 1
        sa, sb = sa + 1, sb + 1
    return sorted(diff, key=lambda k: -diff[k])[:limit]


def area(path):
    top = path.split("/")[1]
    return top if top in AREAS else "other"


def differs(diff):
    return "differs: " + (", ".join(f"`{x}`/`{y}`" for x, y in diff) or "nothing (identical text)")


def report(clones, out, top=60):
    files, rows = clones.files, []
    for saved, group in clones.families()[:top]:
        paths = {files[fi].path for fi, _ in group}
        areas = ", ".join(sorted({area(p) for p in paths}))
        rows.append(f"### {saved} lines: {len(group)} copies in {len(paths)} files ({areas})\n")
        rows += [f"- `{files[fi].path}:{clones.where_lines(fi, r)}` ({clones.lines(fi, r)} lines)" for fi, r in group]
        (fa, sa), (fb, sb) = clones.groups[group[0][1][2][0]][:2]
        rows.append(f"- {differs(substitutions(files[fa], sa, files[fb], sb))}\n")
    rows.append("## Whole functions that are the same once identifiers are normalized\n")
    bodies = defaultdict(list)
    for src in files:
        for name, start, end in src.functions():
            if end - start >= FUNC_MIN:
                bodies[src.norm[start:end]].append((src, name, start, end))
    same = [b for b in bodies.values() if len(b) > 1]
    for group in sorted(same, key=lambda b: (-(len(b) - 1) * (b[0][3] - b[0][2]), b[0][0].path))[:top]:
        src, name, start, end = group[0]
        lo, hi = src.span(start, end)
        names = ", ".join(f"`{s.path}:{n}`" for s, n, _, _ in group[:8]) + (" ..." if len(group) > 8 else "")
        rows.append(f"- {len(group)} x {hi - lo + 1} lines: {names} "
                    + differs(substitutions(src, start, group[1][0], group[1][2], end - start)))
    out.write_text("# Clone families by lines saved\n\n" + "\n".join(rows) + "\n", encoding="utf-8")


def read_baseline(path):
    lines = path.read_text(encoding="utf-8").splitlines()
    if lines[:1] != [BASELINE_VERSION] or lines[1:] != sorted(set(lines[1:])):
        raise ValueError(f"{path}: expected a version 1 baseline with sorted, unique rows")
    rows = {}
    for row in lines[1:]:
        fields = row.split("\t")
        if len(fields) != 2 or not fields[1].isdigit() or int(fields[1]) == 0:
            raise ValueError(f"{path}: invalid row {row!r}: PATH<tab>LINES, LINES over 0")
        rows[fields[0]] = int(fields[1])
    return rows


def check(tree, update=False):
    t0 = time.monotonic()
    clones = Clones(sources(tree))
    counts, path = clones.counts(), tree / BASELINE
    baseline = read_baseline(path)
    over = {p: n for p, n in counts.items() if n > baseline.get(p, 0)}
    under = {p: n for p, n in baseline.items() if counts.get(p, 0) < n}
    index = {src.path: fi for fi, src in enumerate(clones.files)}
    for p, n in sorted(over.items()):
        fi = index[p]
        copies = "; ".join(f"lines {clones.where_lines(fi, r)} match {clones.partner(fi, r)}"
                           for r in clones.regions[fi])
        print(f"{p}: {n} duplicated lines, the baseline allows {baseline.get(p, 0)} ({copies}). Extract the copied code "
              "into one shared helper, or call the helper that exists, instead of copying it; never raise the baseline.",
              file=sys.stderr)
    if over:
        return False
    if update:
        path.write_text("\n".join([BASELINE_VERSION, *sorted(f"{p}\t{n}" for p, n in counts.items())]) + "\n",
                        encoding="utf-8")
        print(f"clones baseline lowered for {len(under)} files")
        return True
    for p in sorted(under):
        print(f"{p}: {counts.get(p, 0)} duplicated lines, under its row of {baseline[p]}: lower it "
              f"(scripts/check/clones.py --update-baseline)", file=sys.stderr)
    if under:
        return False
    print(f"clones ok: {sum(counts.values())} duplicated lines in {len(counts)} files, none over the baseline "
          f"({time.monotonic() - t0:.1f}s)")
    return True


def selftest():
    from contextlib import redirect_stderr, redirect_stdout
    from io import StringIO

    body = """
static int
{name}(const {type} *v, int n, {type} lo)
{{
	int found = 0;

	for (int i = 0; i < n; i++)
	{{
		if (v[i] < lo)
			continue;
		if (v[i] == lo + {k})
			found += 2;
		else
			found++;
	}}
	elog(DEBUG1, "{name} found %d of %d", found, n);
	return found > n / 2 ? found : -found;
}}
"""
    table = "static const int t[] = {\n" + "".join(f"\t{i}, {i + 1}, {i + 2},\n" for i in range(40)) + "};\n"
    short = "int f(int a)\n{\n\treturn a + 1;\n}\n"
    with TemporaryDirectory() as tmp:
        tree = Path(tmp)
        (tree / "src/col").mkdir(parents=True)
        (tree / "scripts/check").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(tree)], check=True)
        baseline = tree / BASELINE
        baseline.write_text(BASELINE_VERSION + "\n", encoding="utf-8")
        write = lambda name, text: (tree / "src" / name).write_text(text, encoding="utf-8")
        a, b = "col/a.c", "col/b.c"
        write(a, body.format(name="count_i32", type="int32", k=1) + table + short)
        write(b, short + table)
        diagnostics, quiet = StringIO(), StringIO()
        with redirect_stdout(quiet), redirect_stderr(diagnostics):
            if not check(tree):
                raise ValueError(f"selftest: a table or a short function is a clone: {diagnostics.getvalue()}")
            write(b, body.format(name="count_f8", type="float8", k=2) + short + table)
            if check(tree) or f"src/{b}: 12 duplicated lines" not in diagnostics.getvalue() or \
                    f"match src/{a}:" not in diagnostics.getvalue() or "shared helper" not in diagnostics.getvalue():
                raise ValueError(f"selftest: a renamed copy is not told with its partner: {diagnostics.getvalue()}")
            if check(tree, update=True):
                raise ValueError("selftest: --update-baseline raised a row")
            baseline.write_text(f"{BASELINE_VERSION}\nsrc/{a}\t12\nsrc/{b}\t12\n", encoding="utf-8")
            if not check(tree):
                raise ValueError(f"selftest: the exact baseline fails: {diagnostics.getvalue()}")
            write(b, short)
            if check(tree) or "lower it" not in diagnostics.getvalue():
                raise ValueError("selftest: a row over the tree is not told")
            if not check(tree, update=True) or baseline.read_text(encoding="utf-8") != BASELINE_VERSION + "\n":
                raise ValueError("selftest: --update-baseline does not lower the rows")
        files = sources(tree)
        if files[0].functions() != [("count_i32", 15, 91), ("f", 347, 354)]:
            raise ValueError(f"selftest: functions {files[0].functions()}")
    if not periodic("ab" * 25) or periodic("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWX"):
        raise ValueError("selftest: periodic")
    print("clones selftest ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("tree", nargs="?", type=Path, default=Path(__file__).resolve().parents[2])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--selftest", action="store_true")
    mode.add_argument("--update-baseline", action="store_true")
    mode.add_argument("--report", type=Path)
    args = parser.parse_args()
    try:
        if args.selftest:
            selftest()
            return 0
        if args.report:
            report(Clones(sources(args.tree.resolve())), args.report)
            return 0
        return 0 if check(args.tree.resolve(), args.update_baseline) else 1
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"clones: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
