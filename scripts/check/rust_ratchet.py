"""Per-crate counts that may only fall, under a workspace total that may only fall.

A baseline row is `crate<TAB>count...`; the row TOTAL holds the ceiling of each count over all crates. A crate may exceed its
row only while the total stays within the ceiling: that is code that moved from another crate.
"""

TOTAL = "TOTAL"


def read_rows(path):
    """{crate: (count, ...)} of a baseline, the TOTAL row included."""
    lines = (line.split() for line in path.read_text(encoding="utf-8").splitlines())
    return {p[0]: tuple(map(int, p[1:])) for p in lines if len(p) > 1 and not p[0].startswith("#")}


def growth(what, counts, rows, column, rel):
    """Violations of one count: crates over their row, unless the workspace total holds, and a total over its ceiling."""
    total = sum(counts.values())
    ceiling = rows[TOTAL][column] if TOTAL in rows else None
    if ceiling is not None and total <= ceiling:
        return []
    out = [
        {"file": f"rust/crates/{c}/src", "line": 1, "detail": f"{what} grew from {limit} to {n} (ratchet {rel})"}
        for c, n in sorted(counts.items())
        for limit in [rows[c][column] if c in rows else 0]
        if n > limit
    ]
    if ceiling is not None:
        out.append({
            "file": "rust/crates", "line": 1,
            "detail": f"{what} of the workspace grew from {ceiling} to {total} (ratchet {rel}): remove the new ones; only moved code may raise a crate",
        })
    return out


def write_rows(path, title, columns):
    """Writes the rows of `columns`, a list of {crate: count}. Refuses a higher total: returns the error, or None."""
    totals = [sum(c.values()) for c in columns]
    old = read_rows(path).get(TOTAL) if path.is_file() else None
    if old and any(new > was for new, was in zip(totals, old)):
        return f"totals {old} would rise to {tuple(totals)}: remove the new ones instead of raising the baseline"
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
    assert grown({"a": 6, "b": 8}) == [], "a move with a lower total passes"
    assert grown({"a": 6, "b": 9}) == [], "a move with an equal total passes"
    assert grown({"a": 6, "b": 10}) == ["rust/crates/b/src", "rust/crates"], "a move with a higher total fails"
    assert grown({"a": 11, "b": 5}) == ["rust/crates/a/src", "rust/crates"], "new code in one crate fails"
    assert grown({**before, "c": 1}) == ["rust/crates/c/src", "rust/crates"], "new code in a new crate fails"
    assert write_rows(path, "test", [{"a": 16}]), "an update may not raise the total"
    assert read_rows(path) == rows, "a refused update writes nothing"
    assert write_rows(path, "test", [{"b": 14}]) is None and read_rows(path) == {TOTAL: (14,), "b": (14,)}
    assert [v["file"] for v in growth("x", {"a": 1}, {"a": (0,)}, 0, "r")] == ["rust/crates/a/src"], "without a total every rise fails"
