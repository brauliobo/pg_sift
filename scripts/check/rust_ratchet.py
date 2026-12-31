"""Per-crate counts that may only fall, under a workspace total that may only fall.

A baseline row is `crate<TAB>count...`; the row TOTAL holds the ceiling of each count over all crates. Only a crate of EDGE, where
Rust meets PostgreSQL, may exceed its row, and only while the total stays within the ceiling: unsafe code moves there from the others.
Another crate rises only for code that moved there from a crate that the landing names: rust-moved.py.
"""

TOTAL = "TOTAL"
EDGE = {"sift-pg-base", "sift-pg-sys"}


def over(counts, limits, ceiling=None):
    """[(crate, limit, count)] of the crates that count more than they may: `limits` holds the rows, `ceiling` the most for all crates."""
    ceiling = sum(limits.values()) if ceiling is None else ceiling
    moved = sum(counts.values()) <= ceiling
    return [(c, limits.get(c, 0), n) for c, n in sorted(counts.items()) if n > limits.get(c, 0) and not (moved and c in EDGE)]


def lower(counts, limits):
    """The new rows of one count: a row only falls, except of a crate that `over` lets rise."""
    refused = {c for c, _, _ in over(counts, limits)}
    return {c: limits.get(c, 0) if c in refused else n for c, n in counts.items()}


def moved(counts, limits, to, source):
    """How much `to` counts more than its row for code that moved there from `source`. ValueError when the move does not explain it."""
    rise, fall = (counts.get(to, 0) - limits.get(to, 0), limits.get(source, 0) - counts.get(source, 0))
    if to == source or rise > 0 and fall < rise:
        raise ValueError(f"{to} counts {rise} more and {source} only {fall} less: remove the new ones instead of raising the baseline")
    return max(rise, 0)


def read_rows(path):
    """{crate: (count, ...)} of a baseline, the TOTAL row included."""
    lines = (line.split() for line in path.read_text(encoding="utf-8").splitlines())
    return {p[0]: tuple(map(int, p[1:])) for p in lines if len(p) > 1 and not p[0].startswith("#")}


def growth(what, counts, rows, column, rel):
    """Violations of one count: crates over their row, and a total over its ceiling."""
    total = sum(counts.values())
    ceiling = rows[TOTAL][column] if TOTAL in rows else None
    out = [
        {"file": f"rust/crates/{c}/src", "line": 1, "detail": f"{what} grew from {limit} to {n} (ratchet {rel})"}
        for c, limit, n in over(counts, {c: row[column] for c, row in rows.items() if c != TOTAL}, ceiling)
    ]
    if ceiling is not None and total > ceiling:
        out.append({
            "file": "rust/crates", "line": 1,
            "detail": f"{what} of the workspace grew from {ceiling} to {total} (ratchet {rel}): remove the new ones",
        })
    return out


def write_rows(path, title, columns):
    """Writes the rows of `columns`, a list of {crate: count}. Refuses a higher total or a crate that may not rise: returns the error, or None."""
    totals = [sum(c.values()) for c in columns]
    was_rows = read_rows(path) if path.is_file() else {}
    old = was_rows.get(TOTAL)
    if old and any(new > was for new, was in zip(totals, old)):
        return f"totals {old} would rise to {tuple(totals)}: remove the new ones instead of raising the baseline"
    risen = [c for i, counts in enumerate(columns) for c, _, _ in over(counts, {c: r[i] for c, r in was_rows.items() if c != TOTAL}, old[i])] if old else []
    if risen:
        return f"{', '.join(sorted(set(risen)))} would rise: only {' and '.join(sorted(EDGE))} may, when the total does not"
    rows = [f"# {title}", "\t".join(map(str, [TOTAL, *totals]))]
    rows += ["\t".join(map(str, [k, *(c.get(k, 0) for c in columns)])) for k in sorted(set().union(*columns)) if any(c.get(k) for c in columns)]
    path.write_text("\n".join(rows) + "\n", encoding="utf-8")
    return None


def selftest(tmp):
    path = tmp / "counts.baseline"
    before = {"a": 10, "b": 5}
    assert write_rows(path, "test", [before]) is None
    rows = read_rows(path)
    assert rows == {TOTAL: (15,), "a": (10,), "b": (5,)}, rows
    grown = lambda counts: [v["file"] for v in growth("x", counts, rows, 0, "r")]
    assert grown(before) == [], "unchanged counts pass"
    assert grown({"a": 6, "b": 8}) == ["rust/crates/b/src"], "a move to a common crate fails"
    assert grown({"a": 6, "b": 5, "sift-pg-base": 4}) == [], "a move to the edge with an equal total passes"
    assert grown({"a": 6, "b": 5, "sift-pg-base": 5}) == ["rust/crates/sift-pg-base/src", "rust/crates"], "a move with a higher total fails"
    assert lower({"a": 6, "b": 8, "sift-pg-base": 1}, before) == {"a": 6, "b": 5, "sift-pg-base": 1}, "only the edge rises"
    assert lower({"a": 10, "b": 5, "sift-pg-base": 1}, before)["sift-pg-base"] == 0, "the edge does not rise with a higher total"
    assert grown({"a": 11, "b": 5}) == ["rust/crates/a/src", "rust/crates"], "new code in one crate fails"
    assert grown({**before, "c": 1}) == ["rust/crates/c/src", "rust/crates"], "new code in a new crate fails"
    assert write_rows(path, "test", [{"a": 16}]), "an update may not raise the total"
    assert read_rows(path) == rows, "a refused update writes nothing"
    assert write_rows(path, "test", [{"b": 14}]) and read_rows(path) == rows, "an update may not raise a common crate"
    assert write_rows(path, "test", [{"b": 5, "sift-pg-sys": 9}]) is None and read_rows(path) == {TOTAL: (14,), "b": (5,), "sift-pg-sys": (9,)}
    assert [v["file"] for v in growth("x", {"a": 1}, {"a": (0,)}, 0, "r")] == ["rust/crates/a/src"], "without a total every rise fails"
    assert moved({"a": 6, "b": 8}, before, "b", "a") == 3, "moved code raises the crate it went to"
    assert moved({"a": 6, "b": 4}, before, "b", "a") == 0, "a crate that falls needs no raise"
    for counts, to, source, why in (({"a": 8, "b": 8}, "b", "a", "a rise above the fall of the named crate"), ({"a": 6, "b": 8}, "b", "c", "the wrong name"),
                                    ({"a": 10, "b": 8}, "b", "a", "a higher total"), ({"a": 6, "b": 8}, "b", "b", "a move inside a crate")):
        try:
            moved(counts, before, to, source)
        except ValueError:
            continue
        raise AssertionError(f"{why} passes")
