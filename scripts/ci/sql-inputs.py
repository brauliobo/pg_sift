#!/usr/bin/env python3
"""Transitive SQL include resolver for test/sql and test/common/sql.

Resolves psql include directives across regression tests:
- \\i PATH resolves relative to the repository root (working directory).
- \\ir PATH resolves relative to the repository root at top level (pg_regress
  feeds test/sql/*.sql to psql on stdin) and relative to the including file
  inside any included file.

Rejects missing targets, include cycles, and unmapped dynamic includes.
"""
from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile

INC_RE = re.compile(r"^[ \t]*\\(ir?)(?:[ \t]+(.*))?$")
BAD_CHARS = set(":`$'\";|*")


class IncludeError(Exception):
    pass


def _norm_rel(path: str) -> str:
    return os.path.normpath(path).replace(os.sep, "/")


def _parse_includes(root: str, rel: str, nested: bool) -> list[str]:
    abs_path = os.path.join(root, rel)
    targets: list[str] = []
    with open(abs_path, encoding="utf-8", errors="replace") as fh:
        for lineno, line in enumerate(fh, 1):
            m = INC_RE.match(line)
            if not m:
                continue
            cmd = m.group(1)
            rest = (m.group(2) or "").strip()
            if not rest:
                raise IncludeError(f"{rel}:{lineno}: empty \\{cmd} include")
            parts = rest.split()
            if len(parts) != 1:
                raise IncludeError(f"{rel}:{lineno}: unmapped dynamic \\{cmd} include: {rest}")
            tok = parts[0]
            if tok.startswith(("-", ":")) or os.path.isabs(tok) or any(ch in BAD_CHARS for ch in tok):
                raise IncludeError(f"{rel}:{lineno}: unmapped dynamic \\{cmd} include: {tok}")
            if cmd == "i" or not nested:
                raw = tok
            else:
                raw = os.path.join(os.path.dirname(rel), tok)
            target = _norm_rel(raw)
            if target == ".." or target.startswith("../") or os.path.isabs(target):
                raise IncludeError(f"{rel}:{lineno}: \\{cmd} target escapes root: {tok}")
            if not os.path.isfile(os.path.join(root, target)):
                raise IncludeError(f"{rel}:{lineno}: missing \\{cmd} target: {target}")
            targets.append(target)
    return targets


class SqlGraph:
    def __init__(self, root: str) -> None:
        self.root = os.path.abspath(root)
        self._direct: dict[tuple[str, bool], list[str]] = {}
        self._closure: dict[tuple[str, bool], frozenset[str]] = {}
        self._text: dict[str, str] = {}

    def direct(self, rel: str, nested: bool) -> list[str]:
        key = (rel, nested)
        if key not in self._direct:
            self._direct[key] = _parse_includes(self.root, rel, nested)
        return self._direct[key]

    def closure(self, rel: str, nested: bool = False, stack: tuple[str, ...] = ()) -> frozenset[str]:
        key = (rel, nested)
        if not stack and key in self._closure:
            return self._closure[key]
        cur_stack = stack + (rel,)
        out: set[str] = set()
        for target in self.direct(rel, nested):
            if target in cur_stack:
                cycle = " -> ".join(cur_stack + (target,))
                raise IncludeError(f"{rel}: include cycle: {cycle}")
            out.add(target)
            out.update(self.closure(target, True, cur_stack))
        frozen = frozenset(out)
        if not stack:
            self._closure[key] = frozen
        return frozen

    def read_text(self, rel: str) -> str:
        if rel not in self._text:
            with open(os.path.join(self.root, rel), encoding="utf-8", errors="replace") as fh:
                self._text[rel] = fh.read()
        return self._text[rel]

    def inline_text(self, rel: str, nested: bool = False, stack: tuple[str, ...] = ()) -> str:
        cur_stack = stack + (rel,)
        out: list[str] = []
        abs_path = os.path.join(self.root, rel)
        with open(abs_path, encoding="utf-8", errors="replace") as fh:
            for lineno, line in enumerate(fh, 1):
                m = INC_RE.match(line)
                if not m:
                    out.append(line)
                    continue
                cmd = m.group(1)
                rest = (m.group(2) or "").strip()
                if not rest:
                    raise IncludeError(f"{rel}:{lineno}: empty \\{cmd} include")
                parts = rest.split()
                if len(parts) != 1:
                    raise IncludeError(f"{rel}:{lineno}: unmapped dynamic \\{cmd} include: {rest}")
                tok = parts[0]
                if tok.startswith(("-", ":")) or os.path.isabs(tok) or any(ch in BAD_CHARS for ch in tok):
                    raise IncludeError(f"{rel}:{lineno}: unmapped dynamic \\{cmd} include: {tok}")
                raw = tok if (cmd == "i" or not nested) else os.path.join(os.path.dirname(rel), tok)
                target = _norm_rel(raw)
                if target == ".." or target.startswith("../") or os.path.isabs(target):
                    raise IncludeError(f"{rel}:{lineno}: \\{cmd} target escapes root: {tok}")
                if not os.path.isfile(os.path.join(self.root, target)):
                    raise IncludeError(f"{rel}:{lineno}: missing \\{cmd} target: {target}")
                if target in cur_stack:
                    cycle = " -> ".join(cur_stack + (target,))
                    raise IncludeError(f"{rel}:{lineno}: include cycle: {cycle}")
                out.append(self.inline_text(target, True, cur_stack))
        return "".join(out)

    def sql_files(self, subdir: str) -> list[str]:
        base = os.path.join(self.root, subdir)
        if not os.path.isdir(base):
            return []
        found: list[str] = []
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames.sort()
            for fn in sorted(filenames):
                if fn.endswith(".sql"):
                    found.append(_norm_rel(os.path.relpath(os.path.join(dirpath, fn), self.root)))
        found.sort()
        return found

    def check_all(self) -> tuple[int, int]:
        tests = self.sql_files("test/sql")
        edges = 0
        for rel in tests:
            edges += len(self.closure(rel, False))
        for rel in self.sql_files("test/common/sql"):
            self.closure(rel, True)
        return len(tests), edges

    def edges(self) -> list[tuple[str, str]]:
        pairs: list[tuple[str, str]] = []
        for rel in self.sql_files("test/sql"):
            stem = rel[len("test/sql/") : -4]
            for inc in sorted(self.closure(rel, False)):
                pairs.append((inc, stem))
        pairs.sort()
        return pairs

    def consumers(self, inputs: list[str]) -> list[str]:
        want = {_norm_rel(p) for p in inputs}
        found: list[str] = []
        for rel in self.sql_files("test/sql"):
            if self.closure(rel, False) & want:
                found.append(rel[len("test/sql/") : -4])
        found.sort()
        return found

    def match_regex(self, pattern: str) -> list[str]:
        rx = re.compile(pattern)
        matched_file: dict[str, bool] = {}

        def file_matches(rel: str) -> bool:
            if rel not in matched_file:
                matched_file[rel] = rx.search(self.read_text(rel)) is not None
            return matched_file[rel]

        found: list[str] = []
        for rel in self.sql_files("test/sql"):
            if file_matches(rel) or any(file_matches(inc) for inc in self.closure(rel, False)):
                found.append(rel[len("test/sql/") : -4])
        found.sort()
        return found

    def testing_needing(self, shipped_pat: str, testing_pat: str) -> list[str]:
        shipped_re = re.compile(r"^(?:" + shipped_pat + r")$") if shipped_pat else None
        testing_re = (
            re.compile(
                r"(?:^[ \t]*(?:(?:set|reset)[ \t]+(?:(?:local|session)[ \t]+)?|show[ \t]+)|set_config\(\s*')"
                r"(" + testing_pat + r")\b",
                re.I | re.M,
            )
            if testing_pat
            else None
        )
        direct_re = re.compile(
            r"sift\._test_|'(?:\$libdir/)?pg_sift'\s*,\s*'sift_test_|^create extension (?:if not exists )?pg_sift_test",
            re.I | re.M,
        )
        probed_re = re.compile(r"current_setting\(\s*'(sift\.\w+)'\s*,\s*true\s*\)")
        if_re = re.compile(r"^[ \t]*\\if\b", re.M)
        set_test_re = re.compile(r"^[ \t]*(?:set|reset)[ \t]+(?:(?:local|session)[ \t]+)?(sift\.test_\w+)", re.I | re.M)
        any_test_re = re.compile(r"sift\.test_\w+")

        def is_shipped(name: str) -> bool:
            return shipped_re is not None and shipped_re.match(name) is not None

        needing: list[str] = []
        for rel in self.sql_files("test/sql"):
            txt = self.inline_text(rel, False)
            if direct_re.search(txt):
                needing.append(rel)
                continue
            probed = set(probed_re.findall(txt))
            if testing_re is not None and any(m not in probed for m in testing_re.findall(txt)):
                needing.append(rel)
                continue
            if not if_re.search(txt) and any(not is_shipped(m) for m in set_test_re.findall(txt)):
                needing.append(rel)
                continue
            if any(m not in probed and not is_shipped(m) for m in any_test_re.findall(txt)):
                needing.append(rel)
                continue
        return needing


def _write(root: str, rel: str, content: str) -> None:
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _expect_error(fn, needle: str) -> None:
    try:
        fn()
    except IncludeError as exc:
        if needle not in str(exc):
            raise AssertionError(f"expected {needle!r} in error, got {exc!r}") from exc
        return
    raise AssertionError(f"expected IncludeError containing {needle!r}, but succeeded")


def selftest() -> int:
    tmp_root = next(
        (p for p in (os.environ.get("SIFT_TMP"), os.environ.get("TMPDIR"), "/dev/shm") if p and os.path.isdir(p)),
        None,
    )
    with tempfile.TemporaryDirectory(dir=tmp_root) as d:
        # Valid DAG: top-level \i and \ir from cwd, nested \ir from including dir, nested \i from cwd, diamond allowed
        _write(d, "test/common/sql/shared/leaf.sql", "SELECT current_setting('server_version_num');\n")
        _write(d, "test/common/sql/shared/cwd_helper.sql", "SELECT sift._test_hook();\n")
        _write(
            d,
            "test/common/sql/shared/mid.sql",
            "\\ir leaf.sql\n\\i test/common/sql/shared/cwd_helper.sql\n",
        )
        _write(
            d,
            "test/sql/a/t1.sql",
            "\\i test/common/sql/shared/mid.sql\n\\i test/common/sql/shared/leaf.sql\n",
        )
        _write(d, "test/sql/a/t2.sql", "\\ir test/common/sql/shared/leaf.sql\n")
        _write(d, "test/sql/a/t3.sql", "SELECT 1;\n")
        _write(d, "test/sql/a/t1_f1.sql", "\\ir test/sql/a/t1.sql\n")

        g = SqlGraph(d)
        ntests, nedges = g.check_all()
        assert ntests == 4 and nedges == 8, f"unexpected counts: {ntests}, {nedges}"
        assert g.consumers(["test/common/sql/shared/leaf.sql"]) == ["a/t1", "a/t1_f1", "a/t2"]
        assert g.consumers(["test/common/sql/shared/cwd_helper.sql"]) == ["a/t1", "a/t1_f1"]
        assert g.consumers(["test/sql/a/t1.sql"]) == ["a/t1_f1"]
        assert g.consumers(["test/sql/a/t3.sql"]) == []
        assert g.match_regex(r"server_version_num") == ["a/t1", "a/t1_f1", "a/t2"]
        assert g.testing_needing("sift\\.test_create_format1", "") == ["test/sql/a/t1.sql", "test/sql/a/t1_f1.sql"]

        # Nested \ir resolves relative to including file, NOT cwd
        _write(d, "test/common/sql/other/bad_rel.sql", "\\ir leaf.sql\n")
        _write(d, "test/sql/a/bad_rel_use.sql", "\\ir test/common/sql/other/bad_rel.sql\n")
        _expect_error(lambda: SqlGraph(d).check_all(), "missing \\ir target: test/common/sql/other/leaf.sql")
        os.remove(os.path.join(d, "test/sql/a/bad_rel_use.sql"))
        os.remove(os.path.join(d, "test/common/sql/other/bad_rel.sql"))

        # Missing \i target
        _write(d, "test/sql/a/missing.sql", "\\i test/common/sql/does_not_exist.sql\n")
        _expect_error(lambda: SqlGraph(d).check_all(), "missing \\i target")
        os.remove(os.path.join(d, "test/sql/a/missing.sql"))

        # Cycle detection
        _write(d, "test/common/sql/cyc/a.sql", "\\ir b.sql\n")
        _write(d, "test/common/sql/cyc/b.sql", "\\ir a.sql\n")
        _write(d, "test/sql/a/cyc.sql", "\\ir test/common/sql/cyc/a.sql\n")
        _expect_error(lambda: SqlGraph(d).check_all(), "include cycle")
        os.remove(os.path.join(d, "test/sql/a/cyc.sql"))
        os.remove(os.path.join(d, "test/common/sql/cyc/a.sql"))
        os.remove(os.path.join(d, "test/common/sql/cyc/b.sql"))

        # Unmapped dynamic includes
        for bad in ("\\i :var\n", "\\ir :'var'\n", "\\i `echo x`\n", "\\ir\n", "\\i a.sql b.sql\n"):
            _write(d, "test/sql/a/dyn.sql", bad)
            _expect_error(lambda: SqlGraph(d).check_all(), "include")
            os.remove(os.path.join(d, "test/sql/a/dyn.sql"))

    print("sql-inputs: selftest ok: \\i/\\ir resolution, transitive consumers, regex/testing predicates, missing/cycle/dynamic rejection")
    return 0


def main(argv: list[str]) -> int:
    default_root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    ap = argparse.ArgumentParser(description="Resolve transitive SQL include edges.")
    ap.add_argument("--root", default=default_root)
    mode = ap.add_mutually_exclusive_group(required=True)
    mode.add_argument("--selftest", action="store_true")
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--consumers", nargs="+", metavar="PATH")
    mode.add_argument("--edges", action="store_true")
    mode.add_argument("--match-regex", metavar="PATTERN")
    mode.add_argument("--testing-needing", action="store_true")
    ap.add_argument("--shipped", default="")
    ap.add_argument("--testing", default="")
    args = ap.parse_args(argv)

    if args.selftest:
        return selftest()

    g = SqlGraph(args.root)
    try:
        if args.check:
            ntests, nedges = g.check_all()
            print(f"sql-inputs: ok, {ntests} tests, {nedges} transitive include edges")
        elif args.consumers is not None:
            for stem in g.consumers(args.consumers):
                print(stem)
        elif args.edges:
            for inc, stem in g.edges():
                print(f"{inc}\t{stem}")
        elif args.match_regex is not None:
            for stem in g.match_regex(args.match_regex):
                print(stem)
        elif args.testing_needing:
            for rel in g.testing_needing(args.shipped, args.testing):
                print(rel)
    except IncludeError as exc:
        print(f"sql-inputs: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
