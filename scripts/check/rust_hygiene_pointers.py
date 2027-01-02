def temporary_output(words, i):
    if words[i:i + 2] != ["&", "mut"]:
        return False
    i += 2
    if words[i:i + 2] == ["opt_ptr", "("]:
        return True
    while i + 2 < len(words) and words[i + 1] == ".":
        i += 2
        if words[i] == "cast":
            while i < len(words) and words[i] not in ("(", ")", ";", ",", "}"):
                i += 1
            return words[i:i + 2] == ["(", ")"] and words[i + 2:i + 3] != ["."]
    return False


def pointer_casts(src):
    words = src.words
    for i, word in enumerate(words):
        if word in ("p2u", "u2p", "pg_ptr", "ptr_u") or (
            word == "as" and words[i+1:i+4] == ["usize", "as", "u64"]
        ):
            yield src.lines[i]


def check_planner_helpers(tree, sources, update, read_baseline):
    from collections import defaultdict
    import sys
    path = tree / "scripts/check/rust-planner-helpers.baseline"
    version = "# rust planner conversions baseline v1"
    limits = read_baseline(path, version)
    counts = defaultdict(int)
    names = {"p2u", "u64_ptr", "u64_const", "node_ptr", "borrow_node", "planner_node",
             "required_node", "planner_operator", "planner_list", "planner_ints", "planner_oids"}
    for src in sources:
        if src.path.startswith("rust/crates/sift-pg-agg-plan/src/"):
            for word in src.words:
                if word in names:
                    counts[word] += 1
    ok = True
    for name, count in sorted(counts.items()):
        if count > limits.get(name, 0):
            print(f"{path}: {name} grew from {limits.get(name, 0)} to {count}. "
                  "Keep the typed PostgreSQL borrow through callers and convert only at the owning host boundary.",
                  file=sys.stderr)
            ok = False
    if ok and update:
        rows = sorted(f"{name}\t{count}" for name, count in counts.items())
        path.write_text("\n".join([version, *rows]) + "\n", encoding="utf-8")
    elif ok and counts != limits:
        print("Lower the planner conversion baseline with --update-baseline.", file=sys.stderr)
        ok = False
    return ok
