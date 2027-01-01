#!/usr/bin/env python3
"""Lets a crate rise in the counts of rust_ratchet.py for code that moved there from another crate.

  scripts/check/rust-moved.py TO FROM   writes the rows of both crates and adds a line to rust-moved.tsv: TO, FROM and what TO counts more

Refused unless FROM falls by at least as much as TO rises, in the same count, and the counts of all crates together do not rise.
Run it in the commit that moves the code. The lander lets a row rise only with a new line in rust-moved.tsv."""

import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rust_ratchet import TOTAL, moved, read_rows  # noqa: E402

CHECK = Path("scripts/check")
KINDS = ("extern_c", "raw_ptr", "many_args", "out_param")


def run(script, *args):
    return subprocess.run([sys.executable, "-I", CHECK / script, *args], capture_output=True, text=True).stdout


def measure(crates):
    """{baseline: {column name: {crate: count}}}, the boundary counts only of `crates`"""
    audit = json.loads(run("rust-ffi-safety.py", "--audit", "--json"))["audit"]
    report = [line.split() for line in run("rust-iface.py", "--report").splitlines()[1:]]
    sites = {crate: run("rust-hygiene.py", "--boundaries", crate) for crate in crates}
    return {
        "rust-unsafe.baseline": {"blocks": audit["unsafe_blocks_by_crate"], "functions": audit["unsafe_fns_by_crate"]},
        "rust-opt-slice.baseline": {"opt_slice": audit["opt_slice_by_crate"]},
        "rust-cvoid.baseline": {"c_void": audit["c_void_by_crate"]},
        "rust-boundary.baseline": {mark: {crate: text.count(f"[{mark}]") for crate, text in sites.items()} for mark in ("av", "ax")},
        "rust-iface.baseline": {kind: {row[0]: int(row[i]) for row in report if row[0] != "total"} for i, kind in enumerate(KINDS, 1)},
    }


def rewrite(path, crates, columns):
    """The text of a baseline with the new rows of `crates`, and [column+rise]."""
    lines, rises = path.read_text(encoding="utf-8").splitlines(), []
    per_kind = "iface" in path.name
    old = {tuple(line.split()[:2]): int(line.split()[2]) for line in lines if not line.startswith("#")} if per_kind else read_rows(path)
    new = {}
    for i, (name, counts) in enumerate(columns.items()):
        limits = {c: old.get((c, name), 0) for c in crates} if per_kind else {c: old.get(c, (0,) * len(columns))[i] for c in crates}
        rise = moved(counts, limits, *crates)
        rises += [f"{name}+{rise}"] if rise else []
        for crate in crates:
            new[(crate, name)] = counts.get(crate, 0)
        new[(TOTAL, name)] = sum(counts.get(c, 0) - limits[c] for c in crates)

    def row(line):
        crate = line.split()[0]
        if crate == TOTAL:
            return "\t".join([TOTAL, *(str(n + new[(TOTAL, name)]) for n, name in zip(old[TOTAL], columns))])
        if crate not in crates:
            return line
        return f"{crate} {line.split()[1]} {new[(crate, line.split()[1])]}" if per_kind else "\t".join([crate, *(str(new[(crate, name)]) for name in columns)])

    return "\n".join(line if line.startswith("#") else row(line) for line in lines) + "\n", rises


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    crates, texts, rises = sys.argv[1:], {}, []
    try:
        for name, columns in measure(crates).items():
            texts[name], risen = rewrite(CHECK / name, crates, columns)
            rises += risen
    except ValueError as error:
        sys.exit(f"rust-moved: {error}")
    if not rises:
        sys.exit(f"rust-moved: {crates[0]} rises in no count")
    for name, text in texts.items():
        (CHECK / name).write_text(text, encoding="utf-8")
    with (CHECK / "rust-moved.tsv").open("a", encoding="utf-8") as log:
        log.write("\t".join([*crates, " ".join(rises)]) + "\n")
    print(f"rust-moved: {crates[0]} may count {' '.join(rises)} more, moved from {crates[1]}")


if __name__ == "__main__":
    main()
