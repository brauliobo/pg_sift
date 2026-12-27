#!/usr/bin/env python3
"""Check ownership boundaries in the C include graph and ratchet existing leaks."""

import argparse
from collections import deque
import os
from pathlib import Path
import posixpath
import re
import sys
from tempfile import TemporaryDirectory


ZONES = {
    "dir_substrate": (
        "core/f1/dirchain/", "core/f1/freelist/", "core/f1/live/", "core/f1/space/", "core/f1/store/",
    ),
    "f1": ("col/f1/", "col/f1_engine/", "table/f1/", "core/f1/", "host_pg/table_f1_", "host_pg/f1_", "host_pg/core_f1_", "host_pg/col_f1_"),
    "f2": ("col/f2/", "col/granule/", "col/skip/", "table/f2/", "core/f2/", "host_pg/table_f2_", "host_pg/f2_", "host_pg/core_f2_"),
    "agg": ("agg/",),
    "bm25": ("bm25/",),
}
DIR_FILES = {
    "core/f1/dirpart.c", "core/f1/page.h", "core/f1/relocate.c",
    "core/f1/lane.c", "core/f1/lane.h",
}
COMMON_ROOTS = ("core/", "col/", "table/")
DISPATCH = {
    "col/am/am.c", "col/am/rel.c", "col/am/sql_dispatch.c", "col/am/track.c",
    "col/am/conn_route.c", "col/am/options.c", "col/am/options_read.c", "col/am/options_test.c",
    "col/am/pg_bridge.c", "col/am/meta_pg.c", "col/am/meta_pg_ext.c", "col/am/router_pg.c", "col/am/router_pg_ext.c", "col/am/tbc_host.c",
    "postgres/am/col/predicates.c", "host_pg/table_am_pg.c", "host_pg/table_util_pg.c",
    "core/meta_peek.c", "core/handler.c", "core/handler_test.c", "core/limits.c",
    "postgres/rt/session.c", "postgres/rt/sql.c",
}
BANNED_ZONES = {
    "f2": ("f1", "dir_substrate"),
    "f1": ("f2",),
    "agg": ("f1", "dir_substrate", "f2"),
    "common": ("f1", "dir_substrate", "f2"),
    "bm25": ("f1", "f2"),
}
CONTRACTS = {
    "f1": "use a neutral header or the selected provider's relation/store ops",
    "f2": "use a neutral header or the selected provider's relation/store ops",
    "dir_substrate": "keep directory layout behind its provider and expose a neutral operation",
    "FORMAT_TOKEN": "use a neutral type or capability and keep format selection in dispatch",
    "F1_READER": "keep the unit reader independent of the aggregate column source",
}
READER = re.compile(r"(?:col/f1/(?:reader|store_ops)|table/f1/(?:rel|reader))[^/]*\.[ch]\Z")
READER_HEADER = ("agg/colsrc", "agg/col_int", "agg/col.")
READER_TOKEN = re.compile(r"\bsift_colsrc_\w*")
GENERATED = {"core/build_id.h", "core/code_id.h"}

FORMAT_NAMES = (
    "format_major", "SIFT_FORMAT2_MAJOR", "SIFT_FMT_F1", "SIFT_FMT_V2", "sift_f2_relation",
    "sift_tbl_is_f2_oid", "SiftF2Store", "SiftColSegment", "SiftDirSnapshot", "SiftTombLog",
)
FORMAT_TOKEN = re.compile(
    r"&&|&\s*(sift_(?:col|tbl)_(?:f1|v2)_ops)\b|\b(" + "|".join(FORMAT_NAMES) + r")\b"
)

BLOCK = r"/\*(?s:.*?)\*/"
TRIVIA = rf"(?:[^\S\n]|{BLOCK})*"
QUOTED = r"""(?:"[^"\\\n]*(?:\\[^\n][^"\\\n]*)*"|'[^'\\\n]*(?:\\[^\n][^'\\\n]*)*')"""
C_MARK = re.compile(r"""[/'"#%]""")
COMMENT = re.compile(rf"{BLOCK}|//[^\n]*")
LITERAL = re.compile(QUOTED)
DIRECTIVE = re.compile(rf"(?:#|%:){TRIVIA}include(?:_next)?\b")
HEADER = re.compile(rf'{TRIVIA}(?:"([^"\n]+)"|<([^>\n]+)>){TRIVIA}(?=//|\n|\Z)')
SPLICE = re.compile(r"\\[ \t]*\n")

BASELINE_VERSION = "# format-isolation baseline v1"
WAVES = {"W1-A", "W1-C", "W2-A", "W2-B", "W2-C", "W3", "W4.1"}


def owner(path):
    if path in DISPATCH:
        return "dispatch"
    if path in DIR_FILES:
        return "dir_substrate"
    for zone, prefixes in ZONES.items():
        if path.startswith(prefixes):
            return zone
    if path.endswith((".c", ".h")) and path.startswith(COMMON_ROOTS):
        return "common"
    return None


def lex(source, scan_tokens):
    if "\0" in source:
        raise ValueError("NUL in C source")
    source = SPLICE.sub("", source)
    includes = []
    code = []
    cursor = search = 0
    leading = True
    while mark := C_MARK.search(source, search):
        start = mark.start()
        search = start + 1
        char = mark[0]
        if char == "/" and source.startswith(("/*", "//"), start):
            match = COMMENT.match(source, start)
            if not match:
                raise ValueError("unterminated comment")
            replacement = " "
        elif char in ('"', "'"):
            match = LITERAL.match(source, start)
            if not match:
                raise ValueError("unterminated literal")
            replacement = "@"
        elif char in ("#", "%"):
            match = DIRECTIVE.match(source, start)
            if not match:
                continue
            newline = source.rfind("\n", cursor, start)
            prefix = source[max(cursor, newline + 1):start]
            if not ((newline >= 0 or leading) and (not prefix or prefix.isspace())):
                continue
            header = HEADER.match(source, match.end())
            if not header or match[0].endswith("include_next"):
                raise ValueError("expected a literal #include header")
            includes.append(header[1] or header[2])
            match = header
            replacement = "@"
        else:
            continue
        if replacement == " ":
            newline = source.rfind("\n", cursor, start)
            prefix = source[max(cursor, newline + 1):start]
            leading = (newline >= 0 or leading) and (not prefix or prefix.isspace())
        else:
            leading = False
        if scan_tokens:
            code.extend((source[cursor:start], replacement))
        cursor = search = match.end()
    if scan_tokens:
        code.append(source[cursor:])
    return includes, "".join(code)


def source_files(roots):
    def fail(error):
        raise error

    if isinstance(roots, (str, Path)):
        roots = [Path(roots)]
    files = {}
    directories = {"core", "col", "table", "agg", "bm25"}
    for root in roots:
        for directory, subdirs, names in os.walk(root, onerror=fail):
            parent = Path(directory).relative_to(root)
            if parent == Path("."):
                directories.update(subdirs)
            for name in [*subdirs, *names]:
                if (Path(directory) / name).is_symlink():
                    raise ValueError(f"{parent / name}: symbolic links in the source tree are unsupported")
            for name in names:
                files[(parent / name).as_posix()] = Path(directory) / name
    return files, directories


def resolve(include, parent, source_dir, files, directories):
    if posixpath.isabs(include):
        base = source_dir[0] if isinstance(source_dir, list) else source_dir
        candidates = (posixpath.relpath(include, base),)
    else:
        candidates = (posixpath.normpath(posixpath.join(parent, include)), posixpath.normpath(include))
    resolved = set(files).intersection(candidates)
    if resolved or GENERATED.intersection(candidates):
        return resolved
    if include.startswith(("./", "../")) or candidates[-1].partition("/")[0] in directories:
        raise ValueError(f"missing project header {include!r}")
    return resolved


def read_graph(source_dir):
    files, directories = source_files(source_dir)
    graph, tokens = {}, {}
    queued = {path for path in files if path.endswith((".c", ".h"))}
    pending = sorted(queued)
    if not pending:
        raise ValueError(f"{source_dir}: no C source files")
    for path in pending:
        zone = owner(path)
        reader = READER.fullmatch(path)
        ban_tokens = zone not in ("f1", "f2", "dispatch")
        parent = posixpath.dirname(path)
        try:
            source = files[path].read_text(encoding="utf-8")
            includes, code = lex(source, reader or ban_tokens)
            edges = set()
            for include in includes:
                edges.update(resolve(include, parent, source_dir, files, directories))
        except (UnicodeError, ValueError) as error:
            raise ValueError(f"src/{path}: {error}") from error
        graph[path] = sorted(edges)
        pending.extend(sorted(edges - queued))
        queued.update(edges)
        if reader:
            tokens[path] = {("F1_READER", match[0]) for match in READER_TOKEN.finditer(code)}
        elif ban_tokens:
            tokens[path] = {
                ("FORMAT_TOKEN", "&" + address if address else name)
                for address, name in FORMAT_TOKEN.findall(code) if address or name
            }
    return graph, tokens


def entry_witnesses(graph, source, forbidden):
    """Yield the shortest path to each entry point into the forbidden set."""
    previous = {source: None}
    queue = deque([source])
    while queue:
        path = queue.popleft()
        for target in graph[path]:
            if target in previous:
                continue
            previous[target] = path
            if target not in forbidden:
                queue.append(target)
                continue
            chain = [target]
            while previous[chain[-1]] is not None:
                chain.append(previous[chain[-1]])
            yield " -> ".join("src/" + node for node in reversed(chain))


def violations(source_dir):
    graph, tokens = read_graph(source_dir)
    by_zone = {zone: set() for zone in ZONES}
    for path in graph:
        zone = owner(path)
        if zone in by_zone:
            by_zone[zone].add(path)
    reader_headers = {path for path in graph if path.startswith(READER_HEADER)}
    found = set()
    for source in graph:
        zone = owner(source)
        for target_zone in BANNED_ZONES.get(zone, ()):
            rule = f"{zone}->{target_zone}"
            found.update((rule, "src/" + source, chain)
                         for chain in entry_witnesses(graph, source, by_zone[target_zone]))
        if READER.fullmatch(source):
            found.update(("F1_READER", "src/" + source, chain)
                         for chain in entry_witnesses(graph, source, reader_headers))
        found.update((rule, "src/" + source, token) for rule, token in tokens.get(source, ()))
    return found


def target_wave(entry):
    rule, source, witness = entry
    nodes = witness.split(" -> ")
    if source.startswith("src/bm25/") and (
        witness == "sift_tbl_is_f2_oid" or rule.startswith("bm25->") and nodes[-2].startswith("src/bm25/")
    ):
        return "W1-C"
    if "src/col/ffi.h" in nodes:
        return "W1-A"
    if "src/core/scan_types.h" in nodes:
        return "W4.1"
    if source.startswith(("src/core/sql/", "src/core/quarantine/", "src/core/meta_peek.", "src/bm25/segment/sql.")):
        return "W2-C"
    if any(node.startswith(("src/col/scope/", "src/col/am/conn_route.", "src/col/keystore/", "src/col/names_text."))
           for node in (source, *nodes)) or witness == "SiftTombLog":
        return "W2-B"
    if source.startswith(("src/col/am/", "src/table/dispatch.", "src/table/utility.")):
        return "W2-A"
    if rule.endswith("->dir_substrate") or witness == "SiftDirSnapshot":
        return "W3"
    if rule.endswith("->f2") or witness in ("SiftF2Store", "sift_f2_relation"):
        return "W4.1"
    return "W1-A"


def read_baseline(path):
    lines = path.read_text(encoding="utf-8").splitlines()
    if lines[:1] != [BASELINE_VERSION] or lines[1:] != sorted(set(lines[1:])):
        raise ValueError(f"{path}: expected a version 1 baseline with sorted, unique rows")
    baseline = {}
    for row in lines[1:]:
        fields = row.split("\t")
        if len(fields) != 4 or not all(fields) or fields[-1] not in WAVES:
            raise ValueError(f"{path}: invalid baseline row: {row!r}")
        *key, wave = fields
        if tuple(key) in baseline:
            raise ValueError(f"{path}: duplicate violation: {row!r}")
        baseline[tuple(key)] = wave
    return baseline


def write_baseline(path, found, existing):
    rows = ["\t".join((*entry, existing.get(entry) or target_wave(entry))) for entry in found]
    path.write_text("\n".join([BASELINE_VERSION, *sorted(rows)]) + "\n", encoding="utf-8")


def check(tree, update=False):
    roots = tree / "src" if (tree / "src").is_dir() else [tree / "include", tree / "postgres" / "include"]
    found = violations(roots)
    path = tree / "scripts/check/format-isolation.baseline"
    baseline = {} if update and not path.exists() else read_baseline(path)
    if update:
        write_baseline(path, found, baseline)
        print(f"format isolation baseline updated ({len(found)} violations)")
        return True
    for rule, source, witness in sorted(found - baseline.keys()):
        contract = CONTRACTS[rule.rsplit("->", 1)[-1]]
        print(f"new {rule}: {source}: {witness}; {contract}", file=sys.stderr)
    for entry in sorted(baseline.keys() - found):
        rule, source, witness = entry
        print(f"stale {rule}: {source}: {witness}; remove the {baseline[entry]} baseline row", file=sys.stderr)
    if found == baseline.keys():
        print(f"format isolation ok ({len(found)} baseline violations)")
        return True
    return False


def selftest():
    def sample(files):
        with TemporaryDirectory() as tmp:
            tree = Path(tmp)
            for name, code in files.items():
                path = tree / "src" / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(code, encoding="utf-8")
            return violations(tree / "src")

    def edge(rule, *nodes):
        return rule, "src/" + nodes[0], " -> ".join("src/" + node for node in nodes)

    cases = [
        ("same owner", {"col/f2/a.c": '#include "core/f2/b.h"', "core/f2/b.h": ""}, set()),
        ("direct F1/F2", {"col/f1/a.c": '#include "col/skip/b.h"',
                         "col/skip/b.h": '#include <table/f1/c.h>', "table/f1/c.h": ""}, {
            edge("f1->f2", "col/f1/a.c", "col/skip/b.h"),
            edge("f2->f1", "col/skip/b.h", "table/f1/c.h"),
        }),
        ("transitive, shortest through public headers", {
            "col/f2/a.c": '#include "core/api.h"\n#include "core/longer.h"',
            "core/api.h": '#include "col/f1/b.h"\n#include "core/longer.h"',
            "core/longer.h": '#include "core/api.h"',
            "col/f1/b.h": "",
        }, {
            edge("f2->f1", "col/f2/a.c", "core/api.h", "col/f1/b.h"),
            edge("common->f1", "core/api.h", "col/f1/b.h"),
            edge("common->f1", "core/longer.h", "core/api.h", "col/f1/b.h"),
        }),
        ("agg via public store ops", {
            "agg/a.c": '#include "core/store/ops.h"',
            "core/store/ops.h": '#include "core/f2/private.h"', "core/f2/private.h": "",
        }, {
            edge("agg->f2", "agg/a.c", "core/store/ops.h", "core/f2/private.h"),
            edge("common->f2", "core/store/ops.h", "core/f2/private.h"),
        }),
        ("BM25 directory substrate", {
            "bm25/a.c": '#include "core/f1/lane.h"',
            "core/f1/lane.h": '#include "core/f1/store/store.h"',
            "core/f1/store/store.h": '#include "core/f1/page.h"',
            "core/f1/page.h": '#include "core/page.h"',
            "core/page.h": "",
        }, set()),
        ("BM25 tomb leak", {"bm25/a.c": '#include "core/f1/tomb/tomb.h"', "core/f1/tomb/tomb.h": ""}, {
            edge("bm25->f1", "bm25/a.c", "core/f1/tomb/tomb.h"),
        }),
        ("neutral page envelope", {
            "core/sink.h": '#include "core/page.h"',
            "core/page.h": "",
            "core/f1/page.h": '#include "core/page.h"',
        }, set()),
        ("BM25 table leak", {"bm25/a.c": '#include <table/f1/a.h>', "table/f1/a.h": ""}, {
            edge("bm25->f1", "bm25/a.c", "table/f1/a.h"),
        }),
        ("distinct entry points into the same zone", {
            "col/f2/a.c": '#include "col/f1/a.h"\n#include "core/api.h"\n#include "core/f1/store/int.h"',
            "core/api.h": '#include "col/f1/a.h"\n#include "col/f1/b.h"',
            "col/f1/a.h": '#include "col/f1/b.h"', "col/f1/b.h": "", "core/f1/store/int.h": "",
        }, {
            edge("f2->f1", "col/f2/a.c", "col/f1/a.h"),
            edge("f2->f1", "col/f2/a.c", "core/api.h", "col/f1/b.h"),
            edge("f2->dir_substrate", "col/f2/a.c", "core/f1/store/int.h"),
            edge("common->f1", "core/api.h", "col/f1/a.h"),
            edge("common->f1", "core/api.h", "col/f1/b.h"),
        }),
        ("relative include", {"col/f2/a.c": '#  include "../f1/x.h"', "col/f1/x.h": ""}, {
            edge("f2->f1", "col/f2/a.c", "col/f1/x.h"),
        }),
        ("include comments and continuations", {
            "col/f2/a.c": '/* multi\nline */ #/**/inc\\\nlude/**/<../f1/x.h> // comment',
            "col/f1/x.h": "",
        }, {
            edge("f2->f1", "col/f2/a.c", "col/f1/x.h"),
        }),
        ("lexical immunity", {"agg/a.c": (
            '/*\n#include "col/f2/x.h"\nformat_major SiftF2Store */\n'
            '// #include "col/f2/x.h" \\\nSIFT_FMT_F1\n'
            'char *s = "SIFT_FMT_V2 \\"#include <col/f2/x.h>\\"";\n'
            'int format_major_next = \'"\';\n'
            'ok && sift_col_f1_ops;\n'
        ), "col/f2/x.h": ""}, set()),
        ("format tokens", {"core/store/ops.h": (
            " ".join(FORMAT_NAMES) + "\n"
            "ok&&&sift_col_f1_ops; &/**/sift_col_v2_ops; &\nsift_tbl_f1_ops; &sift_tbl_v2_ops;"
        )}, {
            ("FORMAT_TOKEN", "src/core/store/ops.h", token)
            for token in (*FORMAT_NAMES, "&sift_col_f1_ops", "&sift_col_v2_ops", "&sift_tbl_f1_ops", "&sift_tbl_v2_ops")
        }),
        ("F1 reader independence", {
            "col/f1/store_ops.c": '#include "core/bridge.h"\nsift_colsrc_next(s);',
            "core/bridge.h": '#include "agg/colsrc.h"',
            "agg/colsrc.h": "",
            "table/f1/rel.h": '#include "agg/col_int.h"',
            "agg/col_int.h": "",
        }, {
            edge("F1_READER", "col/f1/store_ops.c", "core/bridge.h", "agg/colsrc.h"),
            ("F1_READER", "src/" + "col/f1/store_ops.c", "sift_colsrc_next"),
            edge("F1_READER", "table/f1/rel.h", "agg/col_int.h"),
        }),
    ]
    for name, files, expected in cases:
        actual = sample(files)
        if actual != expected:
            raise ValueError(f"selftest {name}: missing {expected - actual}, unexpected {actual - expected}")

    for contents in ('#include HEADER', '#include "core/missing.h"', '#include <missing', '/*', '"'):
        try:
            sample({"col/f2/a.c": contents})
        except ValueError:
            continue
        raise ValueError(f"selftest accepted invalid source {contents!r}")

    from contextlib import redirect_stderr, redirect_stdout
    from io import StringIO

    with TemporaryDirectory() as tmp:
        tree = Path(tmp)
        try:
            violations(tree / "src")
        except FileNotFoundError:
            pass
        else:
            raise ValueError("selftest accepted a missing source directory")
        (tree / "src/core").mkdir(parents=True)
        (tree / "scripts/check").mkdir(parents=True)
        source = tree / "src" / "core/a.c"
        baseline = tree / "scripts/check/format-isolation.baseline"
        source.write_text("format_major", encoding="utf-8")
        baseline.write_text(BASELINE_VERSION + "\n", encoding="utf-8")
        diagnostics = StringIO()
        with redirect_stdout(StringIO()), redirect_stderr(diagnostics):
            if check(tree) or "new FORMAT_TOKEN" not in diagnostics.getvalue():
                raise ValueError("selftest accepted an unlisted violation")
            if not check(tree, update=True) or not check(tree):
                raise ValueError("selftest rejected the exact baseline")
            source.write_text("", encoding="utf-8")
            if check(tree) or "stale FORMAT_TOKEN" not in diagnostics.getvalue():
                raise ValueError("selftest accepted a stale baseline entry")
    print("format-isolation selftest ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", nargs="?", type=Path, default=Path(__file__).resolve().parents[2])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--selftest", action="store_true")
    mode.add_argument("--update-baseline", action="store_true")
    args = parser.parse_args()
    try:
        if args.selftest:
            selftest()
            return 0
        return 0 if check(args.tree.resolve(), args.update_baseline) else 1
    except (OSError, ValueError) as error:
        print(f"format isolation: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
