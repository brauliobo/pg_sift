#!/usr/bin/env python3
# The focus tables of scripts/focus/ (made by scripts/ci/focus-gen.sh): one file NAME.tsv (NAME may hold folders: agg/star.tsv) for each regression test and _hot.tsv, each a single line
# NAME<TAB>FILE:FUNCTION... with the tokens sorted and unique. A row depends only on its test's measured functions and on the hot set, so a file
# is written only when its bytes change and the tests that were not measured keep their files.
#
#   scripts/ci/focus-merge.py WORK TEST...   merge WORK/load.json and WORK/cov/TEST.json into scripts/focus (env OLD, ALL, HOT_PCT, SQL_DIR)
#   scripts/ci/focus-merge.py --selftest
import json, os, sys, tempfile

HOT = "=hot"


def render(name, tokens):
    return name + "\t" + " ".join(sorted(tokens)) + "\n"


def table_files(directory):
    return sorted(os.path.relpath(os.path.join(root, f), directory) for root, _, fs in os.walk(directory) for f in fs)


def sql_tests(sql_dir):
    if not os.path.isdir(sql_dir):
        raise ValueError("focus-merge: SQL_DIR is not a directory: " + sql_dir)
    out = []
    for root, _, fs in os.walk(sql_dir):
        for f in fs:
            if f.endswith(".sql"):
                rel = os.path.relpath(os.path.join(root, f), sql_dir).replace(os.sep, "/")
                out.append(rel[:-4])
    return sorted(out)


def validate_names(names, label):
    if not names:
        raise ValueError("focus-merge: empty " + label)
    seen = set()
    for name in names:
        if not isinstance(name, str) or not name or name == "_hot" or name.startswith("/") or ".." in name.split("/") or any(c.isspace() for c in name):
            raise ValueError("focus-merge: invalid test name in %s: %r" % (label, name))
        if name in seen:
            raise ValueError("focus-merge: duplicate test name in %s: %s" % (label, name))
        seen.add(name)
    return seen


def read_cov_json(path):
    with open(path) as fp:
        data = json.load(fp)
    if not isinstance(data, dict):
        raise ValueError("focus-merge: expected JSON object in " + path)
    for k, v in data.items():
        if not isinstance(k, str) or not isinstance(v, list) or not all(isinstance(x, str) for x in v):
            raise ValueError("focus-merge: invalid coverage mapping in " + path)
    return data


def read_table(directory):
    rows = {}
    for fname in table_files(directory):
        with open(os.path.join(directory, fname)) as fp:
            name, _, tokens = fp.read().rstrip("\n").partition("\t")
        rows[HOT if fname == "_hot.tsv" else name] = set(tokens.split())
    return rows


def prune_empty_dirs(directory):
    for root, _, _ in os.walk(directory, topdown=False):
        if root != directory and not os.listdir(root):
            os.rmdir(root)


def measured(work, test, load):
    data = read_cov_json(os.path.join(work, "cov", test + ".json"))
    return {f + ":" + g for f, gs in data.items() for g in gs if (f, g) not in load}


def merge(directory, work, tests, everything, hot_pct, expected=None):
    test_set = validate_names(tests, "tests")
    if expected is not None:
        expected_set = validate_names(expected, "expected")
        if everything and test_set != expected_set:
            missing = sorted(expected_set - test_set)
            extra = sorted(test_set - expected_set)
            raise ValueError("focus-merge: full replacement set mismatch (missing=%s extra=%s)" % (missing[:5], extra[:5]))
        if not everything and not test_set.issubset(expected_set):
            raise ValueError("focus-merge: unknown tests: " + ", ".join(sorted(test_set - expected_set)))
    elif everything:
        raise ValueError("focus-merge: full replacement requires expected SQL test set")

    load_data = read_cov_json(os.path.join(work, "load.json"))
    load = {(f, g) for f, gs in load_data.items() for g in gs}
    new = {t: measured(work, t, load) for t in tests}
    rows = read_table(directory) if os.path.isdir(directory) else {}
    if everything:
        count = {}
        for tokens in new.values():
            for x in tokens:
                count[x] = count.get(x, 0) + 1
        rows = {HOT: {x for x, c in count.items() if c > len(new) * hot_pct / 100}}
    for t, tokens in new.items():
        rows[t] = tokens - rows.get(HOT, set())
    files = {("_hot" if name == HOT else name) + ".tsv": render(name, tokens) for name, tokens in rows.items()}

    os.makedirs(directory, exist_ok=True)
    if everything:
        for fname in table_files(directory):
            if fname not in files:
                os.remove(os.path.join(directory, fname))
        prune_empty_dirs(directory)
    for fname, text in files.items():
        path = os.path.join(directory, fname)
        existing = None
        if os.path.exists(path):
            with open(path) as fp:
                existing = fp.read()
        if existing != text:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fp:
                fp.write(text)


def selftest():
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../bench/steps"))
    import tmpfs  # noqa: F401  (tempfile on tmpfs)

    def snapshot(directory):
        out = {}
        for f in table_files(directory):
            p = os.path.join(directory, f)
            with open(p) as fp:
                out[f] = (fp.read(), os.stat(p).st_mtime_ns)
        return out

    def measure(work, covs, load=None):
        os.makedirs(work + "/cov", exist_ok=True)
        with open(work + "/load.json", "w") as fp:
            json.dump({"src/a.c": ["loaded"]} if load is None else load, fp)
        for t, fns in covs.items():
            p = os.path.join(work, "cov", t + ".json")
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w") as fp:
                json.dump(fns, fp)

    def expect_fail(fn, out, msg):
        before = snapshot(out)
        try:
            fn()
        except (ValueError, OSError, json.JSONDecodeError):
            assert snapshot(out) == before, msg + ": mutated focus directory"
            return
        raise AssertionError(msg + ": unexpectedly succeeded")

    with tempfile.TemporaryDirectory() as d:
        out, work = d + "/focus", d + "/work"
        covs = {"t1": {"src/a.c": ["loaded", "f", "common"], "src/b.c": ["g"]}, "t2": {"src/a.c": ["common", "h"]}, "t3": {"src/a.c": ["common"]}}
        measure(work, covs)
        merge(out, work, ["t1", "t2", "t3"], True, 50, expected=["t1", "t2", "t3"])
        want = {"_hot.tsv": "=hot\tsrc/a.c:common\n", "t1.tsv": "t1\tsrc/a.c:f src/b.c:g\n", "t2.tsv": "t2\tsrc/a.c:h\n", "t3.tsv": "t3\t\n"}
        got = {f: text for f, (text, _) in snapshot(out).items()}
        assert got == want, got

        # Valid empty coverage object {} survives
        covs["t3"] = {}
        measure(work, covs)
        before = snapshot(out)
        merge(out, work, ["t3"], False, 50, expected=["t1", "t2", "t3"])
        assert snapshot(out) == before, "empty coverage {} should keep t3 unchanged"

        for names in (["t1"], ["t2", "t1"], ["t1", "t2", "t3"]):
            before = snapshot(out)
            merge(out, work, names, False, 50)
            assert snapshot(out) == before, "measuring unchanged tests rewrote a file: " + " ".join(names)

        # Validation failures leave prior bytes, mtimes and _hot.tsv untouched
        expect_fail(lambda: merge(out, work, [], False, 50), out, "empty partial tests")
        expect_fail(lambda: merge(out, work, [], True, 50, expected=["t1", "t2", "t3"]), out, "empty full tests")
        expect_fail(lambda: merge(out, work, ["t1", "t1"], False, 50), out, "duplicate partial tests")
        expect_fail(lambda: merge(out, work, ["t1", "t1"], True, 50, expected=["t1", "t2"]), out, "duplicate full tests")
        expect_fail(lambda: merge(out, work, ["t1", "t2", "t3"], True, 50), out, "full mode without expected")
        expect_fail(lambda: merge(out, work, ["t1", "t2"], True, 50, expected=["t1", "t2", "t3"]), out, "full mode missing expected test")
        expect_fail(lambda: merge(out, work, ["t1", "t2", "t3"], True, 50, expected=["t1", "t2"]), out, "full mode extra test")
        expect_fail(lambda: merge(out, work, ["t1"], False, 50, expected=["t2", "t3"]), out, "partial mode unknown test")

        # Missing or corrupt JSON profiles fail without mutating out
        bad_work = d + "/bad_work"
        measure(bad_work, {"t1": {"src/a.c": ["f"]}})
        expect_fail(lambda: merge(out, bad_work, ["t1", "t2"], False, 50), out, "missing cov/t2.json")
        with open(bad_work + "/cov/t2.json", "w") as fp:
            fp.write("{corrupt")
        expect_fail(lambda: merge(out, bad_work, ["t1", "t2"], False, 50), out, "corrupt cov/t2.json")
        with open(bad_work + "/cov/t2.json", "w") as fp:
            fp.write("[]")
        expect_fail(lambda: merge(out, bad_work, ["t1", "t2"], False, 50), out, "non-dict cov/t2.json")
        with open(bad_work + "/load.json", "w") as fp:
            fp.write("{corrupt")
        expect_fail(lambda: merge(out, bad_work, ["t1"], False, 50), out, "corrupt load.json")
        os.remove(bad_work + "/load.json")
        expect_fail(lambda: merge(out, bad_work, ["t1"], False, 50), out, "missing load.json")

        covs["t2"] = {"src/a.c": ["common", "h2"]}
        measure(work, covs)
        before = snapshot(out)
        merge(out, work, ["t3", "t2"], False, 50)
        after = snapshot(out)
        assert [f for f in after if after[f] != before[f]] == ["t2.tsv"] and after["t2.tsv"][0] == "t2\tsrc/a.c:h2\n"
        merge(out, work, ["t2", "t3"], False, 50)
        assert snapshot(out) == after
        os.remove(work + "/cov/t3.json")
        merge(out, work, ["t1", "t2"], True, 50, expected=["t1", "t2"])
        assert table_files(out) == ["_hot.tsv", "t1.tsv", "t2.tsv"], "a test without a measurement keeps its row"
        covs = {"a/b/t4": {"src/a.c": ["common", "k"]}, "t1": covs["t1"]}
        measure(work, covs)
        merge(out, work, ["a/b/t4", "t1"], False, 50)
        assert table_files(out) == ["_hot.tsv", "a/b/t4.tsv", "t1.tsv", "t2.tsv"], "a test in a folder has its table in the folder"
        assert read_table(out)["a/b/t4"] == {"src/a.c:k"}
        merge(out, work, ["t1"], True, 50, expected=["t1"])
        assert table_files(out) == ["_hot.tsv", "t1.tsv"], "a table that is not measured again goes, and its empty folders with it"
        assert not os.path.exists(out + "/a")
    print("focus-merge: selftest ok: validation, empty coverage, partial preservation, retirement and order independence")


if __name__ == "__main__":
    if sys.argv[1:] == ["--selftest"]:
        selftest()
    else:
        sql_dir = os.environ.get("SQL_DIR")
        try:
            expected = sql_tests(sql_dir) if sql_dir else None
            merge(os.environ["OLD"], sys.argv[1], sys.argv[2:], os.environ["ALL"] == "1", int(os.environ["HOT_PCT"]), expected=expected)
        except (ValueError, OSError, json.JSONDecodeError) as exc:
            print(exc, file=sys.stderr)
            sys.exit(1)
