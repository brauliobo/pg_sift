#!/usr/bin/env python3
"""run.py [--format f2|f1|release] [--only GLOB[|GLOB...]] [--update] [--no-plans] [--plans FILE] [--keys N] [--out DIR] [--jobs N]   (scripts/run/corpus.sh starts the cluster and loads test/corpus/lab.sql)

Every statement of test/corpus/cases/*.sql runs in a NEW backend (psql \\connect) twice, with sift off (the native planner) and on, and the sorted rows must be equal. --jobs N (default 4)
psql sessions for each of off and on take every Nth statement: the statements read the lab and roll back what they write, so they run side by side as the two arms always did. In the
backend of the "on" run the plan is then explained: the Custom Scan (Sift...) nodes it holds and the verdict of sift.explain_why per arm (used, or the slug of the refusal). That
is the plan slug of the statement; test/corpus/plans.tsv pins it, so a statement that stops being engaged (or starts) fails until the file is updated in the same change
(--update rewrites it: read the diff). Libpq environment as for psql (PGHOST, PGPORT, PGUSER, PGDATABASE). Exit 1 on a difference, an error or a plan that is not the pinned one.
"""
import decimal, fnmatch, glob, hashlib, os, re, shutil, subprocess, sys, tempfile, threading

HERE = os.path.dirname(os.path.abspath(__file__))
BASE = "set statement_timeout='90s'; set extra_float_digits=-5; set max_parallel_workers_per_gather=0; set jit=off; set work_mem='256MB';"
# significant digits a float column prints at extra_float_digits=-5; PostgreSQL's float sum depends on the order of the rows (sift's on no order), so the two may round a tie apart by one unit there
FLOAT_DIGITS = {"double precision": 10, "real": 1}
OFF = ("set sift.enable_agg=off; set sift.enable_col_scan=off; set sift.enable_scan=off;")
ON = "set sift.enable_agg=on;" + os.environ.get("CORPUS_ON_SET", "")


HEADER = "# slug\tformats\tf2 nodes\tf2 explain_why\tf1 nodes\tf1 explain_why (formats: both|f2|f1 use 4 cols, split uses 6; ~ leaves a cost-borderline case unpinned, --update keeps it; slug@major overrides one server major)\n"
FORMATS = ("f2", "f1")


def pin_format(fmt):
    if fmt in ("f2", "release"):
        return "f2"
    if fmt == "f1":
        return "f1"
    return None


def parse(here=HERE):
    cases = []
    text = "".join(open(p).read() for p in sorted(glob.glob(os.path.join(here, "cases", "*.sql"))))
    for blk in re.split(r"(?m)^-- @case ", text)[1:]:
        head, _, rest = blk.partition("\n")
        parts = [x.strip() for x in head.split("|")]
        slug = parts[0] if parts else ""
        fam = parts[1] if len(parts) > 1 else ""
        pre, txn, same, body = [], False, [], []
        for line in rest.splitlines():
            if line.startswith("-- @pre "):
                pre.append(line[8:])
            elif line.startswith("-- @txn"):
                txn = True
            elif line.startswith("-- @same"):
                same.append(line[8:].strip())
            elif (not line.strip() or line.startswith("--")) and not body:
                continue
            else:
                body.append(line)
        cases.append(dict(slug=slug, fam=fam, pre=pre, txn=txn, same=same, sql="\n".join(body).strip().rstrip(";").strip()))
    return cases


def resolve_cases(all_cases):
    """Validate case headers and resolve -- @same links to stateless canonical targets."""
    by_slug, errs = {}, []
    for c in all_cases:
        s = c["slug"]
        if not s or not c["fam"]:
            errs.append("malformed @case header: %r" % (s,))
        elif s in by_slug:
            errs.append("duplicate case slug: %s" % s)
        else:
            by_slug[s] = c
    for c in all_cases:
        s, raw = c["slug"], c.get("same") or []
        if not raw:
            c["same"] = None
            continue
        if len(raw) != 1 or not raw[0]:
            errs.append("%s: malformed @same directive" % s)
            continue
        target_slug = raw[0]
        if c["sql"] or c["pre"] or c["txn"]:
            errs.append("%s: @same cannot be combined with SQL, @pre or @txn" % s)
            continue
        if target_slug == s or target_slug not in by_slug:
            errs.append("%s: @same target not found: %s" % (s, target_slug))
            continue
        t = by_slug[target_slug]
        if t.get("same"):
            errs.append("%s: @same target %s is itself an alias" % (s, target_slug))
            continue
        if t["pre"] or t["txn"] or "@K@" in t["sql"] or "@K2@" in t["sql"]:
            errs.append("%s: @same target %s is not stateless" % (s, target_slug))
            continue
        c["same"] = target_slug
        c["sql"] = t["sql"]
    return errs


def keys(slug):
    h = hashlib.sha256(slug.encode()).digest()
    return 1 + int(2000 * (h[0] / 255) ** 2.5), 1 + int(2000 * (h[1] / 255) ** 2.5)


def statement(c):
    k, k2 = keys(c["slug"])
    return c["sql"].replace("@K@", str(k)).replace("@K2@", str(k2))


def script(cases, mode, out):
    """one psql script: a new connection for each (i, case); the rows of case i in out/MODE.i, the plan of the on run in out/plan.i, an error as a line @@ERR"""
    s = ["\\set ON_ERROR_STOP off"]
    for i, c in cases:
        st = statement(c)
        s += ["\\connect", BASE + (OFF if mode == "off" else ON)] + [q if q.rstrip().endswith(";") else q + ";" for q in c["pre"]]
        s.append("\\o %s/%s.%d" % (out, mode, i))
        s.append("begin;" if c["txn"] else "")
        s.append(st + ";")
        s += ["\\if :ERROR", "\\o", "\\echo @@ERR %d :LAST_ERROR_MESSAGE" % i, "\\endif", "\\o"]
        if mode == "off":
            s += ["\\o %s/type.%d" % (out, i), "\\gdesc", "\\o"]
        if c["txn"]:
            s.append("rollback;")
        if mode == "on":
            s.append("\\o %s/plan.%d" % (out, i))
            q = ("explain (costs off) " + st) if not st.lower().startswith("execute") else None
            if q:
                s.append("begin;" if c["txn"] else "")
                s.append(q + ";")
                if c["txn"]:
                    s.append("rollback;")
                s.append("select string_agg(arm || ':' || case when used then 't' else 'f:' || coalesce(slug, '') end, ',' order by arm) from sift.explain_why($q$%s$q$);" % st)
            else:
                s.append("select 'n/a(prepared)';")
            s.append("\\o")
    return "\n".join(s) + "\n"


def run(cases, mode, out, errs, bad):
    p = subprocess.run(["psql", "-X", "-q", "-At", "-v", "ON_ERROR_STOP=0"], input=script(cases, mode, out), capture_output=True, text=True)
    for m in re.finditer(r"@@ERR (\d+) (.*)", p.stdout):
        errs[(mode, int(m.group(1)))] = m.group(2)[:160]
    if p.returncode != 0:
        bad.append("psql of the %s arm exited %d: %s" % (mode, p.returncode, p.stderr.strip()[:300]))


def rows(path):
    return sorted(re.sub(r"\s+$", "", l) for l in open(path).read().splitlines() if l.strip())


def float_digits(path):
    """column index -> significant digits printed, for the float columns of the result described by \\gdesc in path"""
    if not os.path.exists(path):
        return {}
    types = [l.rsplit("|", 1)[-1] for l in open(path).read().splitlines() if "|" in l]
    return {i: FLOAT_DIGITS[t] for i, t in enumerate(types) if t in FLOAT_DIGITS}


def float_close(x, y, digits):
    """two printed floats at most one unit apart in their last significant digit"""
    try:
        dx, dy = decimal.Decimal(x), decimal.Decimal(y)
    except decimal.InvalidOperation:
        return False
    if not (dx.is_finite() and dy.is_finite()):
        return False
    unit = decimal.Decimal(1).scaleb(max(dx.adjusted(), dy.adjusted()) - digits + 1)
    return abs(dx - dy) <= unit


def same_rows(ro, rn, fdig):
    if ro == rn:
        return True
    if len(ro) != len(rn) or not fdig:
        return False
    for a, b in zip(ro, rn):
        ca, cb = a.split("|"), b.split("|")
        if len(ca) != len(cb) or any(x != y and (i not in fdig or not float_close(x, y, fdig[i])) for i, (x, y) in enumerate(zip(ca, cb))):
            return False
    return True


def plan_of(text):
    nodes = sorted(set(re.findall(r"Custom Scan \((Sift[^)]+)\)", text)))
    why = ""
    for l in text.splitlines():
        if re.match(r"^[a-z_]+:[tf]", l) or l.startswith("n/a"):
            why = l.strip()
    return ",".join(nodes) or "-", why or "-"


def load_pinned(pf, bad):
    pinned = {}
    if not os.path.exists(pf):
        return pinned
    for lineno, l in enumerate(open(pf).read().splitlines(), 1):
        if not l or l.startswith("#"):
            continue
        cols = l.split("\t")
        if len(cols) < 4 or not cols[0]:
            bad.append("%s:%d: malformed pin row" % (os.path.basename(pf), lineno))
            continue
        key, tag = cols[0], cols[1]
        if key in pinned:
            bad.append("%s:%d: duplicate pin key %s" % (os.path.basename(pf), lineno, key))
            continue
        if tag == "both" and len(cols) == 4 and cols[2] and cols[3]:
            pinned[key] = {"f2": (cols[2], cols[3]), "f1": (cols[2], cols[3])}
        elif tag in FORMATS and len(cols) == 4 and cols[2] and cols[3]:
            pinned[key] = {tag: (cols[2], cols[3])}
        elif tag == "split" and len(cols) == 6 and all(cols[2:6]):
            pinned[key] = {"f2": (cols[2], cols[3]), "f1": (cols[4], cols[5])}
        else:
            bad.append("%s:%d: malformed pin row" % (os.path.basename(pf), lineno))
    return pinned


def format_pin_row(key, entry):
    has_f2, has_f1 = "f2" in entry, "f1" in entry
    if has_f2 and has_f1:
        if entry["f2"] == entry["f1"]:
            return "%s\tboth\t%s\t%s\n" % (key, entry["f2"][0], entry["f2"][1])
        return "%s\tsplit\t%s\t%s\t%s\t%s\n" % (key, entry["f2"][0], entry["f2"][1], entry["f1"][0], entry["f1"][1])
    if has_f2:
        return "%s\tf2\t%s\t%s\n" % (key, entry["f2"][0], entry["f2"][1])
    if has_f1:
        return "%s\tf1\t%s\t%s\n" % (key, entry["f1"][0], entry["f1"][1])
    raise ValueError("empty pin entry for %s" % key)


def render_pins(all_cases, plans, pinned, fmt="f2"):
    lines = [HEADER]
    for c in all_cases:
        if c.get("same"):
            continue
        s = c["slug"]
        entry = dict(pinned.get(s, {}))
        prior = entry.get(fmt)
        if prior is not None and prior[0] == "~":
            entry[fmt] = ("~", prior[1] or "cost-borderline across majors")
        else:
            entry[fmt] = plans[s]
        lines.append(format_pin_row(s, entry))
    for k, entry in pinned.items():
        if "@" in k:
            lines.append(format_pin_row(k, entry))
    return "".join(lines)


def lookup_pin(pinned, slug, major, fmt):
    if major is not None:
        ov = pinned.get("%s@%d" % (slug, major))
        if ov is not None and fmt in ov:
            return ov[fmt]
    base = pinned.get(slug)
    if base is not None and fmt in base:
        return base[fmt]
    return None


def publish_file(path, content):
    if os.path.exists(path) and open(path).read() == content:
        return False
    parent = os.path.dirname(os.path.abspath(path))
    fd, tmp = tempfile.mkstemp(prefix="." + os.path.basename(path) + ".", dir=parent)
    try:
        with os.fdopen(fd, "w") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except Exception:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise
    return True


def main(a):
    """a run without --out works in a fresh corpus.* directory: removed when the corpus passes, kept (and named) when it fails"""
    if "--selftest" in a:
        return selftest()
    if "--out" in a:
        return check(a, a[a.index("--out") + 1])
    out = tempfile.mkdtemp(prefix="corpus.", dir=os.environ.get("TMPDIR", "/tmp"))
    rc = check(a, out)
    if rc:
        print("corpus: the output is kept in " + out)
    else:
        shutil.rmtree(out)
    return rc


def check(a, out, here=HERE):
    only = a[a.index("--only") + 1] if "--only" in a else "*"
    raw_fmt = a[a.index("--format") + 1] if "--format" in a else "f2"
    fmt = pin_format(raw_fmt)
    if fmt is None:
        print("corpus: unknown format %s (f2, f1 or release)" % raw_fmt)
        return 1
    update, noplans = "--update" in a, "--no-plans" in a
    try:
        jobs = int(a[a.index("--jobs") + 1]) if "--jobs" in a else 4
    except ValueError:
        print("corpus: --jobs must be a positive integer")
        return 1
    if jobs < 1:
        print("corpus: --jobs must be a positive integer")
        return 1
    if update and noplans:
        print("corpus: --update cannot be combined with --no-plans")
        return 1
    if update and only != "*":
        print("corpus: --update with --only changes nothing (the whole corpus is recorded together)")
        return 1

    all_cases = parse(here)
    dupes = resolve_cases(all_cases)
    if dupes:
        for b in dupes:
            print("corpus: " + b)
        return 1

    globs = re.split(r"[|,]", only)
    cases = [c for c in all_cases if any(fnmatch.fnmatch(c["slug"], g) for g in globs)]
    if not cases:
        print("corpus: no statements matched --only %s" % only)
        return 1

    exec_cases, exec_idx, case_exec = [], {}, []
    for c in cases:
        key = c["same"] or c["slug"]
        if key not in exec_idx:
            exec_idx[key] = len(exec_cases)
            exec_cases.append(c)
        case_exec.append(exec_idx[key])

    os.makedirs(out, exist_ok=True)
    errs, bad = {}, []
    part = list(enumerate(exec_cases))
    njobs = min(jobs, len(exec_cases))
    th = [threading.Thread(target=run, args=(part[k::njobs], m, out, errs, bad)) for m in ("off", "on") for k in range(njobs)]
    [t.start() for t in th]
    [t.join() for t in th]

    major = None
    vm = subprocess.run(["psql", "-X", "-At", "-c", "show server_version_num"], capture_output=True, text=True)
    vtxt = vm.stdout.strip()
    if vm.returncode != 0 or not vtxt.isdigit() or int(vtxt) < 10000:
        bad.append("major version lookup failed (exit %d): %s" % (vm.returncode, (vm.stderr or vm.stdout).strip()[:200]))
    else:
        major = int(vtxt) // 10000

    pf = os.path.join(here, a[a.index("--plans") + 1] if "--plans" in a else "plans.tsv")
    pinned = load_pinned(pf, bad)
    alias_slugs = {c["slug"] for c in all_cases if c.get("same")}
    for k in pinned:
        if k.split("@", 1)[0] in alias_slugs:
            bad.append("%s: redundant pin for @same alias %s" % (os.path.basename(pf), k))
    plans, res_cache = {}, {}
    for c, ei in zip(cases, case_exec):
        s = c["slug"]
        if (("off", ei) in errs) or (("on", ei) in errs):
            bad.append("%s: ERROR off=%s on=%s" % (s, errs.get(("off", ei), "-"), errs.get(("on", ei), "-")))
            continue
        if ei not in res_cache:
            off_p = os.path.join(out, "off.%d" % ei)
            on_p = os.path.join(out, "on.%d" % ei)
            plan_p = os.path.join(out, "plan.%d" % ei)
            missing = [name for name, p in (("off", off_p), ("on", on_p)) if not os.path.exists(p)]
            ro = rn = plan_err = plan_val = None
            if not missing:
                ro, rn = rows(off_p), rows(on_p)
                if not os.path.exists(plan_p):
                    plan_err = "missing plan output file"
                else:
                    ptxt = open(plan_p).read()
                    if not ptxt.strip():
                        plan_err = "empty plan output file"
                    else:
                        plan_val = plan_of(ptxt)
            res_cache[ei] = (missing, ro, rn, plan_err, plan_val)
        missing, ro, rn, plan_err, plan_val = res_cache[ei]
        if missing:
            bad.append("%s: missing %s output file" % (s, "/".join(missing)))
            continue
        if not same_rows(ro, rn, float_digits(os.path.join(out, "type.%d" % ei))):
            bad.append("%s: ROWS differ (%d off, %d on): %s" % (s, len(ro), len(rn), " || ".join(x[:60] for x in [l for l in rn if l not in set(ro)][:2] + [l for l in ro if l not in set(rn)][:2])))
        if plan_err is not None:
            bad.append("%s: %s" % (s, plan_err))
            continue
        plans[s] = plan_val
        if major is None:
            continue
        pin = lookup_pin(pinned, c["same"] or s, major, fmt)
        if not noplans and not update and pin is not None and pin[0] == "~":
            continue
        if not noplans and not update and pin is not None and pin != plans[s]:
            bad.append("%s: PLAN changed: pinned %s [%s], now %s [%s] (update test/corpus/plans.tsv in the same change if it is meant)" % (s, pin[0], pin[1], plans[s][0], plans[s][1]))
        elif not noplans and not update and pin is None:
            bad.append("%s: no pinned plan (scripts/run/corpus.sh --update records it)" % s)
    if update and not bad and len(plans) == len(all_cases):
        publish_file(pf, render_pins(all_cases, plans, pinned, fmt))
    engaged = sum(1 for n, w in plans.values() if n != "-")
    for b in bad:
        print("corpus: " + b)
    print("corpus: %d statements, %d engaged, %d problems" % (len(cases), engaged, len(bad)))
    return 1 if bad else 0


def selftest():
    import contextlib, io
    tmp = tempfile.mkdtemp(prefix="corpus-selftest.", dir=os.environ.get("TMPDIR", "/tmp"))
    old_path = os.environ.get("PATH", "")
    old_mode = os.environ.get("CORPUS_STUB_MODE")
    old_major = os.environ.get("CORPUS_STUB_MAJOR")
    try:
        bindir = os.path.join(tmp, "bin")
        os.makedirs(bindir)
        psql_stub = os.path.join(bindir, "psql")
        with open(psql_stub, "w") as f:
            f.write("""#!/usr/bin/env python3
import os, re, sys
mode = os.environ.get("CORPUS_STUB_MODE", "ok")
args = sys.argv[1:]
if "-c" in args and "show server_version_num" in args:
    if mode == "bad_major":
        sys.stderr.write("connection failed\\n")
        sys.exit(2)
    print(os.environ.get("CORPUS_STUB_MAJOR", "180000"))
    sys.exit(0)
if mode == "exit2":
    sys.exit(2)
text = sys.stdin.read()
targets = re.findall(r"(?m)^\\\\o (\\S+)$", text)
for t in targets:
    base = os.path.basename(t)
    kind, idx = base.split(".")
    idx = int(idx)
    if mode == "missing_on" and kind == "on" and idx == 1:
        continue
    if mode == "missing_plan" and kind == "plan" and idx == 1:
        continue
    if mode == "empty_plan" and kind == "plan" and idx == 1:
        open(t, "w").write("")
        continue
    if mode == "arm_err" and kind == "on" and idx == 1:
        print("@@ERR 1 simulated runtime error")
        continue
    if kind in ("off", "on"):
        if mode == "empty_rows" and idx == 1:
            open(t, "w").write("")
        elif mode == "row_mismatch" and kind == "on" and idx == 1:
            open(t, "w").write("WRONG\\n")
        elif mode.startswith("float_") and idx == 1:
            on = {"float_tie": "537.4457813", "float_far": "537.4457814", "float_numeric": "537.4457813"}[mode]
            open(t, "w").write("0|%s\\n" % (on if kind == "on" else "537.4457812"))
        else:
            open(t, "w").write("1\\n")
    elif kind == "plan":
        if mode == "alt_plans":
            if idx == 0:
                open(t, "w").write("Custom Scan (Sift Index Scan)\\nsingle:t\\n")
            elif idx == 1:
                open(t, "w").write("Custom Scan (Sift Index Scan)\\nsingle:t\\n")
            else:
                open(t, "w").write("Seq Scan on events\\nsingle:f:cost\\n")
        elif idx == 0:
            open(t, "w").write("Custom Scan (Sift Ordered Scan)\\nsingle:t\\n")
        else:
            open(t, "w").write("Seq Scan on events\\nsingle:f:cost\\n")
    elif kind == "type" and mode.startswith("float_") and idx == 1:
        open(t, "w").write("dow|integer\\navg|%s\\n" % ("numeric" if mode == "float_numeric" else "double precision"))
sys.exit(0)
""")
        os.chmod(psql_stub, 0o755)
        os.environ["PATH"] = bindir + os.pathsep + old_path

        def make_fixture(name, extra_sql=""):
            d = os.path.join(tmp, name)
            os.makedirs(os.path.join(d, "cases"))
            with open(os.path.join(d, "cases", "01.sql"), "w") as f:
                f.write("-- @case c_ok | agg | ok\nSELECT 1;\n-- @case c_two | agg | two\nSELECT 2;\n" + extra_sql)
            orig = HEADER + "c_ok\tboth\t~\tcost-borderline across majors\nc_two\tboth\tSift Ordered Scan\tsingle:t\nc_two@17\tboth\t-\tsingle:f:cost\n"
            pf = os.path.join(d, "plans.tsv")
            with open(pf, "w") as f:
                f.write(orig)
            return d, pf, orig

        def run_case(mode, args, extra_sql=""):
            os.environ["CORPUS_STUB_MODE"] = mode
            d, pf, orig = make_fixture(mode + "_" + "_".join(a.strip("-") for a in args), extra_sql)
            out = os.path.join(d, "out")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = check(args, out, here=d)
            return rc, buf.getvalue(), open(pf).read(), orig, pf

        # Every error / incomplete mode must fail with its specific diagnostic and leave plans.tsv byte-identical
        for mode, args, extra, want in [
            ("exit2", ["--update", "--jobs", "1"], "", "exited 2"),
            ("missing_on", ["--update", "--jobs", "1"], "", "missing on output file"),
            ("missing_plan", ["--update", "--jobs", "1"], "", "missing plan output file"),
            ("empty_plan", ["--update", "--jobs", "1"], "", "empty plan output file"),
            ("bad_major", ["--update", "--jobs", "1"], "", "major version lookup failed"),
            ("arm_err", ["--update", "--jobs", "1"], "", "ERROR off=- on=simulated runtime error"),
            ("row_mismatch", ["--update", "--jobs", "1"], "", "ROWS differ"),
            ("float_far", ["--update", "--jobs", "1"], "", "ROWS differ"),
            ("float_numeric", ["--update", "--jobs", "1"], "", "ROWS differ"),
            ("ok", ["--no-plans", "--update", "--jobs", "1"], "", "cannot be combined with --no-plans"),
            ("ok", ["--only", "c_ok", "--update", "--jobs", "1"], "", "--update with --only"),
            ("ok", ["--only", "no_such_slug", "--jobs", "1"], "", "no statements matched"),
            ("ok", ["--update", "--jobs", "1"], "-- @case c_ok | agg | dup\nSELECT 3;\n", "duplicate case slug: c_ok"),
        ]:
            rc, msg, after, orig, _ = run_case(mode, args, extra)
            assert rc != 0, "expected failure for %s %s" % (mode, args)
            assert want in msg, "expected %r in output for %s, got: %s" % (want, mode, msg)
            assert after == orig, "pins mutated on failure %s %s" % (mode, args)

        # A float8 one unit apart in the 10th digit: an order-dependent sum on either side of a rounding tie
        rc, msg, _, _, _ = run_case("float_tie", ["--no-plans", "--jobs", "1"])
        assert rc == 0, "expected float_tie to pass: " + msg

        # Genuine empty row files (existing 0-byte off/on) succeed and preserve ~, other format, and @major
        rc, msg, after, orig, pf = run_case("empty_rows", ["--update", "--jobs", "1"])
        assert rc == 0, "expected empty_rows --update to pass: " + msg
        expected = HEADER + "c_ok\tboth\t~\tcost-borderline across majors\nc_two\tsplit\t-\tsingle:f:cost\tSift Ordered Scan\tsingle:t\nc_two@17\tboth\t-\tsingle:f:cost\n"
        assert after == expected, "unexpected updated pins:\n%s" % after
        # Second identical update must not rewrite the file
        mtime0 = os.stat(pf).st_mtime_ns
        assert not publish_file(pf, expected), "unchanged pins should not be rewritten"
        assert os.stat(pf).st_mtime_ns == mtime0, "unchanged pins mtime changed"

        # Round-trip real corpus plans: 472 logical cases (470 canonical + 2 @same), 470 pinned keys (419 shared, 51 split; updated after 9823f63ced)
        real_cases = parse(HERE)
        assert not resolve_cases(real_cases), "real corpus failed resolve_cases"
        assert len(real_cases) == 472, "expected 472 corpus cases, got %d" % len(real_cases)
        assert len({c["slug"] for c in real_cases}) == 472, "duplicate slugs in real corpus"
        assert sum(1 for c in real_cases if c["same"]) == 2, "expected 2 @same aliases"
        by_slug = {c["slug"]: c for c in real_cases}
        assert by_slug["c3_gs_sets_three"]["same"] == "agg_grouping_sets"
        assert by_slug["c3_gs_sets_three"]["sql"] == by_slug["agg_grouping_sets"]["sql"]
        assert by_slug["c2_eav_pivot_two"]["same"] == "arch_eav_pivot"
        assert by_slug["c2_eav_pivot_two"]["sql"] == by_slug["arch_eav_pivot"]["sql"]
        for ctrl in ("acc_prepared_generic", "acc_prepared_custom", "acc_prepared_auto", "scope_param_join_generic", "scope_param_join_custom"):
            assert by_slug[ctrl]["same"] is None and by_slug[ctrl]["pre"] and "@K@" in by_slug[ctrl]["sql"], "prepared control altered: " + ctrl
        for pat, want_slug in (("agg_*", "agg_grouping_sets"), ("c3_gs_*", "c3_gs_sets_three"), ("arch_*", "arch_eav_pivot"), ("c2_*", "c2_eav_pivot_two")):
            matched = [c["slug"] for c in real_cases if fnmatch.fnmatch(c["slug"], pat)]
            assert want_slug in matched, "selector %s missed %s" % (pat, want_slug)
        bp = []
        real_pins = load_pinned(os.path.join(HERE, "plans.tsv"), bp)
        assert not bp, "malformed real pins: %s" % (bp,)
        assert len(real_pins) == 470, "expected 470 pinned keys, got %d" % len(real_pins)
        f2 = {k: v["f2"] for k, v in real_pins.items() if "f2" in v}
        f1 = {k: v["f1"] for k, v in real_pins.items() if "f1" in v}
        assert len(f2) == 470 and len(f1) == 470, "expected 470 pins per format"
        assert sum(1 for k in f2 if f2[k] == f1[k]) == 419, "expected 419 shared pins"
        assert sum(1 for k in f2 if f2[k] != f1[k]) == 51, "expected 51 divergent pins"
        assert real_pins["s2_group_date_bin"]["f2"][0] == "~" and real_pins["s2_group_date_bin"]["f1"][0] == "~"
        raw_plans = open(os.path.join(HERE, "plans.tsv")).read()
        data_lines = [l for l in raw_plans.splitlines() if l and not l.startswith("#")]
        assert len(data_lines) == 470
        assert sum(1 for l in data_lines if l.split("\t")[1] == "both") == 419
        assert sum(1 for l in data_lines if l.split("\t")[1] == "split") == 51
        assert render_pins(real_cases, f2, real_pins, "f2") == raw_plans, "round-trip mismatch for f2"
        assert render_pins(real_cases, f1, real_pins, "f1") == raw_plans, "round-trip mismatch for f1"

        # Unified format mutation tests: single-format update (split/join), missing-format rejection, @major precedence
        def run_uni(name, pins_txt, args, mode="ok", major="180000"):
            os.environ["CORPUS_STUB_MODE"] = mode
            os.environ["CORPUS_STUB_MAJOR"] = major
            d = os.path.join(tmp, "uni_" + name)
            os.makedirs(os.path.join(d, "cases"))
            open(os.path.join(d, "cases", "01.sql"), "w").write(
                "-- @case c_tilde | agg | tilde\nSELECT 1;\n"
                "-- @case c_join | agg | join\nSELECT 2;\n"
                "-- @case c_split | agg | split\nSELECT 3;\n"
            )
            pf_u = os.path.join(d, "plans.tsv")
            open(pf_u, "w").write(pins_txt)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc_u = check(args, os.path.join(d, "out"), here=d)
            return rc_u, buf.getvalue(), open(pf_u).read(), pf_u

        base_uni = (
            HEADER
            + "c_tilde\tboth\t~\tcost-borderline across majors\n"
            + "c_join\tsplit\tSift Ordered Scan\tsingle:t\t-\tsingle:f:cost\n"
            + "c_split\tboth\tSift Index Scan\tsingle:t\n"
            + "c_split@17\tf2\t-\tsingle:f:cost\n"
            + "c_join@19\tsplit\tSift Index Scan\tsingle:t\tSift Ordered Scan\tsingle:t\n"
        )
        # Single-format f2 update: c_join joins to both (-/single:f:cost), c_split splits (f2 -> -, f1 stays Sift Index Scan), ~ and @major preserved
        rc, msg, after, pf_u = run_uni("upd_f2", base_uni, ["--format", "f2", "--update", "--jobs", "1"])
        assert rc == 0, "unified f2 update failed: " + msg
        want_after_f2 = (
            HEADER
            + "c_tilde\tboth\t~\tcost-borderline across majors\n"
            + "c_join\tboth\t-\tsingle:f:cost\n"
            + "c_split\tsplit\t-\tsingle:f:cost\tSift Index Scan\tsingle:t\n"
            + "c_split@17\tf2\t-\tsingle:f:cost\n"
            + "c_join@19\tsplit\tSift Index Scan\tsingle:t\tSift Ordered Scan\tsingle:t\n"
        )
        assert after == want_after_f2, "unexpected unified f2 update:\n" + after
        # Verify f2 and release pass on PG18, while f1 fails only on c_split (which kept Sift Index Scan for f1)
        rc, msg, _, _ = run_uni("chk_f2_18", after, ["--format", "f2", "--jobs", "1"])
        assert rc == 0, "unified f2 check failed: " + msg
        rc, msg, _, _ = run_uni("chk_rel_18", after, ["--format", "release", "--jobs", "1"])
        assert rc == 0, "unified release check failed: " + msg
        rc, msg, _, _ = run_uni("chk_f1_18_diff", after, ["--format", "f1", "--jobs", "1"])
        assert rc != 0 and "c_split: PLAN changed" in msg, "expected f1 mismatch on c_split: " + msg
        # Single-format f1 update with alt_plans: c_join splits (f2 stays -, f1 becomes Sift Index Scan), c_split joins to both (-/single:f:cost)
        rc, msg, after_f1, _ = run_uni("upd_f1", after, ["--format", "f1", "--update", "--jobs", "1"], mode="alt_plans")
        assert rc == 0, "unified f1 update failed: " + msg
        want_after_f1 = (
            HEADER
            + "c_tilde\tboth\t~\tcost-borderline across majors\n"
            + "c_join\tsplit\t-\tsingle:f:cost\tSift Index Scan\tsingle:t\n"
            + "c_split\tboth\t-\tsingle:f:cost\n"
            + "c_split@17\tf2\t-\tsingle:f:cost\n"
            + "c_join@19\tsplit\tSift Index Scan\tsingle:t\tSift Ordered Scan\tsingle:t\n"
        )
        assert after_f1 == want_after_f1, "unexpected unified f1 update:\n" + after_f1

        # One-major-only mutation: c_split@17 overrides ONLY f2 on PG17, leaving PG17 f1 and PG18 f2 on base pins
        maj_uni = (
            HEADER
            + "c_tilde\tboth\t~\tcost-borderline across majors\n"
            + "c_join\tboth\t-\tsingle:f:cost\n"
            + "c_split\tboth\t-\tsingle:f:cost\n"
            + "c_split@17\tf2\tSift Index Scan\tsingle:t\n"
        )
        rc, msg, _, _ = run_uni("maj17_f2", maj_uni, ["--format", "f2", "--jobs", "1"], major="170000")
        assert rc != 0 and "c_split: PLAN changed: pinned Sift Index Scan" in msg, "expected PG17 f2 override to fire: " + msg
        rc, msg, _, _ = run_uni("maj17_f1", maj_uni, ["--format", "f1", "--jobs", "1"], major="170000")
        assert rc == 0, "PG17 f1 should fall back to base pin: " + msg
        rc, msg, _, _ = run_uni("maj18_f2", maj_uni, ["--format", "f2", "--jobs", "1"], major="180000")
        assert rc == 0, "PG18 f2 should ignore @17 override: " + msg

        # Missing format must fail (no missing-F1-means-F2 fallback); --no-plans still checks rows without pins
        f2_only = (
            HEADER
            + "c_tilde\tboth\t~\tcost-borderline across majors\n"
            + "c_join\tf2\t-\tsingle:f:cost\n"
            + "c_split\tboth\t-\tsingle:f:cost\n"
        )
        rc, msg, _, _ = run_uni("miss_f1", f2_only, ["--format", "f1", "--jobs", "1"])
        assert rc != 0 and "c_join: no pinned plan" in msg, "f2-only row must not satisfy f1: " + msg
        rc, msg, _, _ = run_uni("noplans_ok", f2_only, ["--format", "f1", "--no-plans", "--jobs", "1"])
        assert rc == 0, "--no-plans should ignore missing pin when rows match: " + msg
        rc, msg, _, _ = run_uni("bad_fmt", f2_only, ["--format", "bogus", "--jobs", "1"])
        assert rc != 0 and "unknown format" in msg, "expected unknown format failure: " + msg

        # Malformed unified rows and failure atomicity
        bad_uni = HEADER + "c_tilde\tbogus\t-\tsingle:f:cost\n"
        rc, msg, after_bad, _ = run_uni("bad_tag", bad_uni, ["--format", "f2", "--update", "--jobs", "1"])
        assert rc != 0 and "malformed pin row" in msg and after_bad == bad_uni

        # Shared stateless @same validation, coalesced execution, family selection and independent failure labels
        def run_same(name, sql_txt, pins_txt, args, mode="ok"):
            os.environ["CORPUS_STUB_MODE"] = mode
            os.environ["CORPUS_STUB_MAJOR"] = "180000"
            d = os.path.join(tmp, "same_" + name)
            os.makedirs(os.path.join(d, "cases"))
            open(os.path.join(d, "cases", "01.sql"), "w").write(sql_txt)
            pf_s = os.path.join(d, "plans.tsv")
            open(pf_s, "w").write(pins_txt)
            out_s = os.path.join(d, "out")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc_s = check(args, out_s, here=d)
            return rc_s, buf.getvalue(), out_s

        same_sql = (
            "-- @case fam_a_q | fam_a | canonical\nSELECT 1;\n"
            "-- @case fam_b_q | fam_b | alias\n-- @same fam_a_q\n\n-- section divider\n"
            "-- @case prep_g | access | generic\n-- @pre set plan_cache_mode = force_generic_plan;\nSELECT @K@;\n"
            "-- @case prep_c | access | custom\n-- @pre set plan_cache_mode = force_custom_plan;\nSELECT @K@;\n"
            "-- @case prep_a | access | auto\n-- @pre prepare pq(int) as select $1;\nSELECT @K@;\n"
        )
        same_pins = (
            HEADER
            + "fam_a_q\tsplit\tSift Ordered Scan\tsingle:t\t-\tsingle:f:cost\n"
            + "prep_g\tboth\t-\tsingle:f:cost\n"
            + "prep_c\tboth\t-\tsingle:f:cost\n"
            + "prep_a\tboth\t-\tsingle:f:cost\n"
        )
        # Selecting each family alone runs once and resolves canonical SQL and pin
        rc, msg, out_s = run_same("only_a", same_sql, same_pins, ["--format", "f2", "--only", "fam_a_*", "--jobs", "1"])
        assert rc == 0 and "1 statements" in msg and os.path.exists(os.path.join(out_s, "off.0")) and not os.path.exists(os.path.join(out_s, "off.1")), "fam_a_* failed: " + msg
        rc, msg, out_s = run_same("only_b", same_sql, same_pins, ["--format", "f2", "--only", "fam_b_*", "--jobs", "1"])
        assert rc == 0 and "1 statements" in msg and os.path.exists(os.path.join(out_s, "off.0")) and not os.path.exists(os.path.join(out_s, "off.1")), "fam_b_* failed: " + msg
        # Selecting both coalesces to 1 execution while reporting 2 logical statements
        rc, msg, out_s = run_same("both_coal", same_sql, same_pins, ["--format", "f2", "--only", "fam_a_q|fam_b_q", "--jobs", "1"])
        assert rc == 0 and "2 statements, 2 engaged, 0 problems" in msg, "coalesced run failed: " + msg
        assert os.path.exists(os.path.join(out_s, "off.0")) and not os.path.exists(os.path.join(out_s, "off.1")), "pair did not coalesce to 1 execution"
        # Prepared controls never coalesce (3 executions for 3 statements)
        rc, msg, out_s = run_same("prep_all", same_sql, same_pins, ["--format", "f2", "--only", "prep_*", "--jobs", "1"])
        assert all(os.path.exists(os.path.join(out_s, "off.%d" % i)) for i in range(3)), "prepared controls must execute independently"
        # Row mismatch on a coalesced pair reports two independent failure labels
        rm_sql = "-- @case c_first | agg | first\nSELECT 0;\n" + same_sql
        rm_pins = HEADER + "c_first\tboth\tSift Ordered Scan\tsingle:t\n" + same_pins[len(HEADER):]
        rc, msg, _ = run_same("row_mismatch_both", rm_sql, rm_pins, ["--format", "f2", "--only", "c_first|fam_a_q|fam_b_q", "--jobs", "1"], mode="row_mismatch")
        assert rc != 0 and "fam_a_q: ROWS differ" in msg and "fam_b_q: ROWS differ" in msg, "expected two row-mismatch labels: " + msg
        # Corrupted refusal pin fails with two independent failure labels when both are selected, and alias slug when selected alone
        corrupt_pins = (
            HEADER
            + "fam_a_q\tsplit\tSift Ordered Scan\tsingle:t\t-\tsingle:f:wrong\n"
            + "prep_g\tboth\t-\tsingle:f:cost\n"
            + "prep_c\tboth\t-\tsingle:f:cost\n"
            + "prep_a\tboth\t-\tsingle:f:cost\n"
        )
        rc, msg, _ = run_same("corrupt_both", same_sql, corrupt_pins, ["--format", "f1", "--only", "fam_a_q|fam_b_q", "--jobs", "1"])
        assert rc != 0 and "fam_a_q: PLAN changed" in msg and "fam_b_q: PLAN changed" in msg, "expected two failure labels: " + msg
        rc, msg, _ = run_same("corrupt_b_only", same_sql, corrupt_pins, ["--format", "f1", "--only", "fam_b_*", "--jobs", "1"])
        assert rc != 0 and "fam_b_q: PLAN changed" in msg and "fam_a_q:" not in msg, "expected alias-only failure label: " + msg
        # Redundant pin row for an @same alias is rejected
        dup_pin = same_pins + "fam_b_q\tsplit\tSift Ordered Scan\tsingle:t\t-\tsingle:f:cost\n"
        rc, msg, _ = run_same("redundant_pin", same_sql, dup_pin, ["--format", "f2", "--only", "fam_a_q", "--jobs", "1"])
        assert rc != 0 and "redundant pin for @same alias fam_b_q" in msg, "expected redundant alias pin failure: " + msg
        # Invalid @same forms are rejected (missing, chain, SQL body, @pre, @txn, stateful target)
        for bad_name, bad_sql, want in [
            ("missing", "-- @case a | f | n\n-- @same nope\n", "@same target not found"),
            ("chain", "-- @case a | f | n\nSELECT 1;\n-- @case b | f | n\n-- @same a\n-- @case c | f | n\n-- @same b\n", "is itself an alias"),
            ("with_sql", "-- @case a | f | n\nSELECT 1;\n-- @case b | f | n\n-- @same a\nSELECT 1;\n", "cannot be combined with SQL"),
            ("with_pre", "-- @case a | f | n\nSELECT 1;\n-- @case b | f | n\n-- @pre set jit=off;\n-- @same a\n", "cannot be combined with SQL"),
            ("target_pre", "-- @case a | f | n\n-- @pre set jit=off;\nSELECT 1;\n-- @case b | f | n\n-- @same a\n", "is not stateless"),
            ("target_txn", "-- @case a | f | n\n-- @txn\nSELECT 1;\n-- @case b | f | n\n-- @same a\n", "is not stateless"),
            ("target_key", "-- @case a | f | n\nSELECT @K@;\n-- @case b | f | n\n-- @same a\n", "is not stateless"),
        ]:
            rc, msg, _ = run_same("bad_" + bad_name, bad_sql, HEADER, ["--jobs", "1"])
            assert rc != 0 and want in msg, "expected %r for %s, got: %s" % (want, bad_name, msg)

        print("corpus run.py selftest: ok")
        return 0
    finally:
        os.environ["PATH"] = old_path
        if old_mode is None:
            os.environ.pop("CORPUS_STUB_MODE", None)
        else:
            os.environ["CORPUS_STUB_MODE"] = old_mode
        if old_major is None:
            os.environ.pop("CORPUS_STUB_MAJOR", None)
        else:
            os.environ["CORPUS_STUB_MAJOR"] = old_major
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
