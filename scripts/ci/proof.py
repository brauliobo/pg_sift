#!/usr/bin/env python3
"""CI coverage-equivalence proof helper (scope detection, PG18 runner, gate check).

Subcommands:
  scope --base REF [--only REGEX] [--repo DIR] [--tmp-dir DIR] [--github-output FILE]
  run   --base REF --out-dir DIR [--repo DIR] [--format f1|f2]
  gate  --proof-result RES --pg18-tests JSON --pg18-result RES ...
  --selftest
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Dict, List, Optional, Tuple


TEST_ROOTS = ("test/sql", "test/t", "test/isolation", "test/expected")


def _git(repo: Path, *args: str, check: bool = True, env: Optional[Dict[str, str]] = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=check,
        env=env,
    )


def compute_scope(repo: Path, base: str, only: str, tmp_dir: Path) -> Dict[str, str]:
    """Detect whether proof is required, independently of fastpg, even when only an old test disappears."""
    out = {
        "proof": "false",
        "proof_base": "",
        "proof_survivors": "",
        "proof_f1": "false",
    }
    if base == "all" or only:
        return out
    mb = _git(repo, "merge-base", base, "HEAD").stdout.strip()
    diff = _git(repo, "diff", "--name-status", "--no-renames", mb, "HEAD", "--", *TEST_ROOTS).stdout
    deleted = [line for line in diff.splitlines() if line.startswith("D\t") or line.startswith("D ")]
    if not deleted:
        return out

    out["proof"] = "true"
    out["proof_base"] = mb
    ledger_path = tmp_dir / "case-ledger-scope.json"
    subprocess.run(
        [
            sys.executable,
            "-I",
            str(repo / "scripts/ci/case-ledger.py"),
            "build",
            "--base",
            mb,
            "--head",
            "HEAD",
            "--repo",
            str(repo),
            "--out",
            str(ledger_path),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if ledger_path.is_file():
        data = json.loads(ledger_path.read_text(encoding="utf-8"))
        parts: List[str] = []
        for cid in sorted({str(r.get("new_case", "")) for r in data.get("rows", []) if r.get("new_case")}):
            if cid.startswith("sql:"):
                parts.append("installcheck-" + re.escape(cid[4:]))
            elif cid.startswith("tap:"):
                parts.append("tap(-shell)?-" + re.escape(cid[4:]))
            elif cid.startswith("isolation:"):
                parts.append("isolation-[0-9]+")
        if parts:
            out["proof_survivors"] = "^(" + "|".join(dict.fromkeys(parts)) + ")$"
        need_f1 = any(
            "f1" in (c.get("ambient_formats") or [])
            for c in data.get("old_cases", {}).values()
        )
        out["proof_f1"] = "true" if need_f1 else "false"
    return out


def _proof_jobs() -> int:
    raw = (
        os.environ.get("PROOF_JOBS")
        or os.environ.get("SIFT_JOBS")
        or os.environ.get("SIFT_MAKE_JOBS")
    )
    if raw:
        try:
            jobs = int(raw)
        except ValueError:
            jobs = 1
    else:
        jobs = 4
    jobs = max(1, min(jobs, 8))
    try:
        base_port = int(os.environ.get("SIFT_PORT") or 56100)
        max_port = int(os.environ.get("SIFT_PORT_MAX") or 56999)
        if max_port >= base_port:
            jobs = min(jobs, max_port - base_port + 1)
    except ValueError:
        pass
    return max(1, jobs)


# Total runs per side (initial + repeat passes) when rechecking culprit tests.
# At 5 runs per side, a 50/50 jittery edge hits all 5 old runs and misses all
# 5 new runs with probability 2^-10 (~0.098%); any edge that differs across
# any pair enters repeat_delta in coverage-equivalence.py and is marked unstable.


def run_proof(
    repo: Path,
    base: str,
    out_dir: Path,
    fmt_filter: Optional[str] = None,
) -> int:
    """Build/validate the case ledger and run the PG18 instrumented comparison."""
    out_dir.mkdir(parents=True, exist_ok=True)
    ledger_path = out_dir / "case-ledger.json"
    build_cmd = [
        sys.executable,
        "-I",
        str(repo / "scripts/ci/case-ledger.py"),
        "build",
        "--base",
        base,
        "--head",
        "HEAD",
        "--repo",
        str(repo),
        "--out",
        str(ledger_path),
    ]
    mapping_path = repo / "scripts/ci/case-ledger-mappings.json"
    if mapping_path.is_file():
        build_cmd.extend(["--mapping", str(mapping_path)])
    subprocess.run(build_cmd, check=True)
    subprocess.run(
        [
            sys.executable,
            "-I",
            str(repo / "scripts/ci/case-ledger.py"),
            "validate",
            "--ledger",
            str(ledger_path),
        ],
        check=True,
    )
    ledger = json.loads(ledger_path.read_text(encoding="utf-8"))
    sql_rows = [
        r for r in ledger.get("rows", [])
        if str(r.get("old_case", "")).startswith("sql:")
    ]
    if not sql_rows:
        return 0
    formats = sorted({
        str(r.get("variant", "f2:default")).split(":", 1)[0]
        for r in sql_rows
    })
    if fmt_filter is not None:
        formats = [f for f in formats if f == fmt_filter]
        if not formats:
            return 0
    per_fmt: Dict[str, Tuple[List[str], List[str]]] = {}
    for fmt in formats:
        fmt_rows = [
            r for r in sql_rows
            if str(r.get("variant", "f2:default")).split(":", 1)[0] == fmt
        ]
        fmt_old = sorted({r["old_case"][4:] for r in fmt_rows})
        fmt_new = sorted({
            r["new_case"][4:]
            for r in fmt_rows
            if str(r.get("new_case", "")).startswith("sql:")
        })
        if not fmt_new:
            print(
                f"proof: dropped survivor: old SQL cases for {fmt} have no surviving successor",
                file=sys.stderr,
            )
            return 1
        per_fmt[fmt] = (fmt_old, fmt_new)
    # Measure both base and HEAD test suites against HEAD's production build so
    # coverage sets share the exact same .gcno inventory, line numbers, and CFG.
    prod_changed = (
        _git(
            repo,
            "diff",
            "--quiet",
            base,
            "HEAD",
            "--",
            "src",
            "postgres",
            "include",
            "rust",
            "shaders",
            "sql",
            "Makefile",
            "pg_sift.control",
            "scripts/build",
            check=False,
        ).returncode
        != 0
    )
    base_wt = out_dir / "base-wt"
    _git(repo, "worktree", "add", "--detach", str(base_wt), "HEAD")
    jobs = _proof_jobs()

    def _measure(
        meas_repo: Path,
        meas_out: Path,
        meas_tmp: Path,
        fmt: str,
        tests: List[str],
        allow_diff: bool,
    ) -> None:
        cmd = [
            sys.executable,
            "-I",
            str(repo / "scripts/ci/coverage-equivalence.py"),
            "measure",
            "--repo",
            str(meas_repo),
            "--out-dir",
            str(meas_out),
            "--cache-dir",
            str(shared_cache),
            "--tmp-dir",
            str(meas_tmp),
            "--jobs",
            str(jobs),
            "--format",
            fmt,
        ]
        if allow_diff:
            cmd.append("--allow-regress-diff")
        cmd.extend(tests)
        subprocess.run(cmd, check=True)

    try:
        _git(base_wt, "rm", "-rf", "-q", "test")
        _git(base_wt, "checkout", base, "--", "test")
        shared_cache = out_dir / "cache"
        failed_variants: List[subprocess.CalledProcessError] = []
        for fmt in formats:
            old_sql, new_sql = per_fmt[fmt]
            old_dir = out_dir / f"old-{fmt}"
            new_dir = out_dir / f"new-{fmt}"
            _measure(base_wt, old_dir, out_dir / f"tmp-old-{fmt}", fmt, old_sql, prod_changed)
            _measure(repo, new_dir, out_dir / f"tmp-new-{fmt}", fmt, new_sql, False)
            cmp_base = [
                sys.executable,
                "-I",
                str(repo / "scripts/ci/coverage-equivalence.py"),
                "compare-profiles",
                "--old-dir",
                str(old_dir),
                "--new-dir",
                str(new_dir),
                "--old-tests",
                *old_sql,
                "--new-tests",
                *new_sql,
                "--variant",
                f"{fmt}:default",
                "--witness-dir",
                str(out_dir / "witnesses"),
                "--witness-name",
                f"{fmt}_default",
                "--enforce",
            ]
            accepted_ledger = repo / "scripts/ci/coverage-accepted.tsv"
            if accepted_ledger.is_file():
                cmp_base.extend([
                    "--accepted-ledger",
                    str(accepted_ledger),
                    "--base",
                    base,
                    "--repo",
                    str(repo),
                ])
            extra_pairs: List[str] = []
            cmp_res = subprocess.run(cmp_base, capture_output=True, text=True, check=False)
            # Only measure repeat passes on the culprit tests that actually
            # produced a coverage gap, skipping extra runs when old - new is
            # already empty.
            if cmp_res.returncode != 0 and cmp_res.stdout.lstrip().startswith("{"):
                report = json.loads(cmp_res.stdout)
                res_obj = report.get("result", {})
                culprits = res_obj.get("repeatable_missing_old_tests") or []
                if not res_obj.get("comparability_errors") and culprits:
                    old_rep = out_dir / f"old-{fmt}-b"
                    _measure(base_wt, old_rep, out_dir / f"tmp-old-{fmt}-b", fmt, culprits, prod_changed)
                    extra_pairs.extend(["--baseline-pair", str(old_dir), str(old_rep)])
                    new_set = set(new_sql)
                    new_culprits = [t for t in culprits if t in new_set]
                    if not new_culprits and len(new_sql) <= 8:
                        new_culprits = list(new_sql)
                    if new_culprits:
                        new_rep = out_dir / f"new-{fmt}-b"
                        _measure(repo, new_rep, out_dir / f"tmp-new-{fmt}-b", fmt, new_culprits, False)
                        extra_pairs.extend(["--baseline-pair", str(new_dir), str(new_rep)])
                    cmp_res = subprocess.run(
                        [*cmp_base, *extra_pairs],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
            if cmp_res.stdout:
                sys.stdout.write(cmp_res.stdout)
            if cmp_res.stderr:
                sys.stderr.write(cmp_res.stderr)
            if cmp_res.returncode != 0:
                failed_variants.append(subprocess.CalledProcessError(cmp_res.returncode, [*cmp_base, *extra_pairs]))
        if failed_variants:
            raise failed_variants[0]
    finally:
        _git(repo, "worktree", "remove", "--force", str(base_wt), check=False)
    return 0


def check_gate(
    proof_result: str,
    checks: List[Tuple[str, bool, str]],
) -> List[str]:
    """Return a list of failure messages if proof or any scheduled affected native job did not succeed."""
    errs: List[str] = []
    if proof_result != "success":
        errs.append(f"proof job result is '{proof_result}' (expected 'success')")
    for name, scheduled, result in checks:
        if scheduled and result != "success":
            errs.append(f"affected job '{name}' was scheduled but result is '{result}' (expected 'success')")
    return errs


def selftest(repo: Path) -> int:
    tmp_root = os.environ.get("TMPDIR") or os.environ.get("SIFT_TMP") or "/dev/shm"
    with tempfile.TemporaryDirectory(prefix="sift-proof-st.", dir=tmp_root) as d:
        root = Path(d)
        fx = root / "repo"
        fx.mkdir()
        git_env = dict(
            os.environ,
            GIT_AUTHOR_NAME="Test",
            GIT_AUTHOR_EMAIL="test@example.com",
            GIT_COMMITTER_NAME="Test",
            GIT_COMMITTER_EMAIL="test@example.com",
        )
        _git(fx, "init", "-q", env=git_env)
        (fx / "scripts/ci").mkdir(parents=True)
        (fx / "test/sql/agg").mkdir(parents=True)
        (fx / "test/sql/col/f2").mkdir(parents=True)
        (fx / "test/expected/agg").mkdir(parents=True)
        (fx / "test/expected/col/f2").mkdir(parents=True)
        (fx / "scripts/ci/case-ledger.py").symlink_to(repo / "scripts/ci/case-ledger.py")
        (fx / "scripts/ci/format1-skip.txt").write_text("col/f2/*\ninstallcheck-col/f2/*\n", encoding="utf-8")
        (fx / "scripts/ci/smoke.txt").write_text("", encoding="utf-8")
        (fx / "test/sql/agg/demo_old.sql").write_text("SELECT 1;\n", encoding="utf-8")
        (fx / "test/expected/agg/demo_old.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
        (fx / "test/sql/col/f2/only_f2.sql").write_text("SELECT 1;\n", encoding="utf-8")
        (fx / "test/expected/col/f2/only_f2.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
        _git(fx, "add", ".", env=git_env)
        _git(fx, "commit", "-q", "-m", "base", env=git_env)
        base_sha = _git(fx, "rev-parse", "HEAD", env=git_env).stdout.strip()

        # 1. Non-deleting addition does not trigger proof
        (fx / "test/sql/agg/demo_extra.sql").write_text("SELECT 2;\n", encoding="utf-8")
        _git(fx, "add", ".", env=git_env)
        _git(fx, "commit", "-q", "-m", "add", env=git_env)
        s_add = compute_scope(fx, base_sha, "", root)
        assert s_add["proof"] == "false", f"addition should not trigger proof: {s_add}"

        # 2. Deletion-only (dropped survivor) triggers proof independently of fastpg
        (fx / "test/sql/agg/demo_old.sql").unlink()
        (fx / "test/expected/agg/demo_old.out").unlink()
        _git(fx, "add", "-A", env=git_env)
        _git(fx, "commit", "-q", "-m", "drop", env=git_env)
        s_drop = compute_scope(fx, base_sha, "", root)
        assert s_drop["proof"] == "true" and s_drop["proof_base"] == base_sha, f"deletion did not trigger proof: {s_drop}"
        assert s_drop["proof_survivors"] == "", f"dropped survivor should have empty survivors: {s_drop}"
        assert s_drop["proof_f1"] == "true", f"deleted F1-eligible test should set proof_f1=true: {s_drop}"

        # 3. Exact move to surviving F1-eligible location populates proof_survivors;
        #    also touch an F2-only test to verify per-format filtering in run_proof.
        (fx / "test/sql/agg/demo_surv.sql").write_text("SELECT 1;\n", encoding="utf-8")
        (fx / "test/expected/agg/demo_surv.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
        (fx / "test/sql/col/f2/only_f2.sql").write_text("-- touched\nSELECT 1;\n", encoding="utf-8")
        _git(fx, "add", "-A", env=git_env)
        _git(fx, "commit", "-q", "-m", "move", env=git_env)
        s_move = compute_scope(fx, base_sha, "", root)
        assert s_move["proof"] == "true" and "installcheck-agg/demo_surv" in s_move["proof_survivors"], f"missing survivor: {s_move}"

        # 4. Gate enforcement: missing/skipped proof or affected native job fails
        assert check_gate("skipped", [("pg18", True, "success")]), "skipped proof must fail gate"
        assert check_gate("success", [("pg18", True, "skipped")]), "skipped scheduled pg18 must fail gate"
        assert check_gate("success", [("sanitizers", True, "failure")]), "failed sanitizers must fail gate"
        assert not check_gate("success", [("pg18", True, "success"), ("pg17", False, "skipped")]), "valid gate should pass"

        # 5. run_proof profiles base twice (shared cache) and passes --baseline-a/--baseline-b
        log_path = root / "ce-calls.jsonl"
        mode_path = root / "ce-mode.txt"
        real_ce = repo / "scripts/ci/coverage-equivalence.py"
        stub = fx / "scripts/ci/coverage-equivalence.py"
        stub.write_text(
            f"""#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

LOG = Path({str(log_path)!r})
MODE = Path({str(mode_path)!r})
REAL_CE = {str(real_ce)!r}

def rec(stable_cnt, unstable_cnt):
    return "\\n".join([
        json.dumps({{
            "format_version": "2",
            "data_file": "src/core/cache_slot.gcda",
            "files": [{{
                "file": "src/core/cache_slot.c",
                "functions": [{{"name": "cache_get", "execution_count": 1}}],
                "lines": [{{"line_number": 10, "count": 1, "function_name": "cache_get", "branches": [
                    {{"count": stable_cnt, "source_block_id": 1, "destination_block_id": 2}},
                ]}}],
            }}],
        }}),
        json.dumps({{
            "format_version": "2",
            "data_file": "src/core/cache_slot.gcda",
            "files": [{{
                "file": "src/core/cacheindex.h",
                "functions": [],
                "lines": [{{"line_number": 12, "count": 1, "branches": [
                    {{"count": unstable_cnt, "source_block_id": 3, "destination_block_id": 4}},
                ]}}],
            }}],
        }}),
    ]) + "\\n"

argv = sys.argv[1:]
with LOG.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(argv) + "\\n")

if argv[0] == "measure":
    out_dir = Path(argv[argv.index("--out-dir") + 1])
    meas_repo = Path(argv[argv.index("--repo") + 1])
    fmt_idx = argv.index("--format")
    tests = [a for a in argv[fmt_idx + 2:] if not a.startswith("--")]
    out_dir.mkdir(parents=True, exist_ok=True)
    src_marker = (meas_repo / "postgres/demo.c").read_text(encoding="utf-8").strip() if (meas_repo / "postgres/demo.c").is_file() else ""
    (out_dir / "meta.json").write_text(
        json.dumps({{"pg_version": "PostgreSQL 18.7", "gcov_version": "gcov 16.2.1", "gcno_count": 4, "src_marker": src_marker}}),
        encoding="utf-8",
    )
    mode = MODE.read_text(encoding="utf-8").strip()
    name = out_dir.name
    is_rep = name.endswith("-b")
    for t in tests:
        if mode == "clean-pass":
            body = rec(1, 0)
        elif mode == "unstable-single-culprit":
            # Only agg/demo_old hits the unstable edge; col/f2/only_f2 never does.
            if name.startswith("old-") and not is_rep and t == "agg/demo_old":
                body = rec(1, 1)
            else:
                body = rec(1, 0)
        elif mode == "flaky-on-recheck":
            if name.startswith("old-") or (name.startswith("new-") and is_rep):
                body = rec(1, 0)
            else:
                body = rec(0, 0)
        elif name.startswith("old-") and not is_rep:
            body = rec(1, 1)
        elif name.startswith("old-") and is_rep:
            body = rec(1, 0)
        elif mode == "unstable-only":
            body = rec(1, 0)
        else:
            body = rec(0, 0)
        p = out_dir / "profiles" / f"{{t}}.jsonl"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body, encoding="utf-8")
    sys.exit(0)

res = subprocess.run([sys.executable, "-I", REAL_CE, *argv], check=False)
sys.exit(res.returncode)
""",
            encoding="utf-8",
        )

        # 5a. Base-unstable-only gap -> exits 0 with ::warning naming edge, two base measures sharing cache
        mode_path.write_text("unstable-only", encoding="utf-8")
        r_unst = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(root / "out-unst"), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_unst.returncode == 0, f"unstable-only proof run should exit 0: rc={r_unst.returncode} stderr={r_unst.stderr}"
        assert "::warning::" in r_unst.stderr and "src/core/cacheindex.h:12" in r_unst.stderr, (
            f"missing ::warning naming unstable edge: {r_unst.stderr!r}"
        )
        calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
        f1_measures = [
            c for c in calls
            if c[0] == "measure" and c[c.index("--format") + 1] == "f1"
        ]
        f2_measures = [
            c for c in calls
            if c[0] == "measure" and c[c.index("--format") + 1] == "f2"
        ]
        assert f1_measures, "expected measure calls for f1"
        for c in f1_measures:
            m_tests = [a for a in c[c.index("--format") + 2:] if not a.startswith("--")]
            assert "col/f2/only_f2" not in m_tests, f"f1 measure must exclude F2-only tests: {m_tests}"
            assert "--allow-regress-diff" not in c, f"unchanged src/ must not pass --allow-regress-diff: {c}"
        for c in f2_measures:
            m_tests = [a for a in c[c.index("--format") + 2:] if not a.startswith("--")]
            assert "col/f2/only_f2" in m_tests, f"f2 measure must include F2-only tests: {m_tests}"
        caches = {c[c.index("--cache-dir") + 1] for c in calls if c[0] == "measure"}
        assert len(caches) == 1, f"all measure calls should share one HEAD build cache-dir: {caches}"
        f2_base_measures = [
            c for c in f2_measures
            if Path(c[c.index("--out-dir") + 1]).name.startswith("old-f2")
        ]
        assert len(f2_base_measures) == 2, (
            f"expected 2 base measure calls for f2, got {len(f2_base_measures)}"
        )
        assert all("--jobs" in c for c in calls if c[0] == "measure"), f"measure calls missing --jobs: {calls}"
        cmp_calls = [c for c in calls if c[0] == "compare-profiles"]
        assert any("--baseline-pair" in c for c in cmp_calls), (
            f"compare-profiles missing --baseline-pair on repeat baseline: {cmp_calls}"
        )

        # 5a2. Clean PASS skips old-*-b completely; single-culprit unstable gap
        #      measures old-f2-b only on the culprit test (excluding unrelated tests).
        log_path.unlink()
        mode_path.write_text("clean-pass", encoding="utf-8")
        r_pass = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(root / "out-pass"), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_pass.returncode == 0, f"clean-pass proof run should exit 0: rc={r_pass.returncode} stderr={r_pass.stderr}"
        pass_calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
        pass_b_measures = [
            c for c in pass_calls
            if c[0] == "measure" and Path(c[c.index("--out-dir") + 1]).name.endswith("-b")
        ]
        assert not pass_b_measures, f"clean PASS must skip old-*-b measures: {pass_b_measures}"

        log_path.unlink()
        mode_path.write_text("unstable-single-culprit", encoding="utf-8")
        r_single = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(root / "out-single"), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_single.returncode == 0, f"single-culprit unstable should exit 0: rc={r_single.returncode} stderr={r_single.stderr}"
        single_calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
        f2_b_calls = [
            c for c in single_calls
            if c[0] == "measure" and Path(c[c.index("--out-dir") + 1]).name == "old-f2-b"
        ]
        assert len(f2_b_calls) == 1, f"expected 1 old-f2-b call, got {f2_b_calls}"
        f2_b_tests = [a for a in f2_b_calls[0][f2_b_calls[0].index("--format") + 2:] if not a.startswith("--")]
        assert f2_b_tests == ["agg/demo_old"], f"old-f2-b should only re-measure culprit test, got {f2_b_tests}"

        # 5b. Stable loss even with baselines -> exits non-zero
        mode_path.write_text("stable-loss", encoding="utf-8")
        r_fail = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(root / "out-fail"), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_fail.returncode != 0, "stable loss proof run must exit non-zero"

        # 5c. Production postgres/ change: base-wt keeps HEAD's postgres/ (with base's test/) and
        #     passes --allow-regress-diff only to old-* measure calls.
        (fx / "postgres").mkdir(exist_ok=True)
        (fx / "postgres/demo.c").write_text("v2\n", encoding="utf-8")
        _git(fx, "add", "postgres/demo.c", env=git_env)
        _git(fx, "commit", "-q", "-m", "prod change", env=git_env)
        log_path.unlink()
        mode_path.write_text("unstable-only", encoding="utf-8")
        out_prod = root / "out-prod"
        r_prod = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(out_prod), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_prod.returncode == 0, f"prod-change proof run should exit 0: rc={r_prod.returncode} stderr={r_prod.stderr}"
        prod_calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
        prod_measures = [c for c in prod_calls if c[0] == "measure"]
        for c in prod_measures:
            out_name = Path(c[c.index("--out-dir") + 1]).name
            if out_name.startswith("old-"):
                assert "--allow-regress-diff" in c, f"old measure must pass --allow-regress-diff when src/ changed: {c}"
            else:
                assert "--allow-regress-diff" not in c, f"new measure must never pass --allow-regress-diff: {c}"
        old_meta = json.loads((out_prod / "old-f1/meta.json").read_text(encoding="utf-8"))
        new_meta = json.loads((out_prod / "new-f1/meta.json").read_text(encoding="utf-8"))
        assert old_meta["src_marker"] == "v2" and new_meta["src_marker"] == "v2", (
            f"old and new must measure against HEAD src/: old={old_meta} new={new_meta}"
        )

        # 5d. Flaky edge that hits both old-a and old-b, misses new-a, then flips on
        #     symmetric new-b repeat -> classified as unstable (exit 0 + ::warning::).
        log_path.unlink()
        mode_path.write_text("flaky-on-recheck", encoding="utf-8")
        r_flaky = subprocess.run(
            [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
             "--base", base_sha, "--out-dir", str(root / "out-flaky"), "--repo", str(fx)],
            capture_output=True, text=True, check=False,
        )
        assert r_flaky.returncode == 0, f"flaky-on-recheck should exit 0: rc={r_flaky.returncode} stderr={r_flaky.stderr}"
        assert "::warning::" in r_flaky.stderr and "src/core/cache_slot.c:10" in r_flaky.stderr, (
            f"missing ::warning naming unstable edge: {r_flaky.stderr!r}"
        )
        flaky_calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
        new_b_measures = [
            c for c in flaky_calls
            if c[0] == "measure"
            and Path(c[c.index("--out-dir") + 1]).name.startswith("new-")
            and Path(c[c.index("--out-dir") + 1]).name.endswith("-b")
        ]
        assert new_b_measures, f"expected symmetric new-*-b repeat measure call: {flaky_calls}"

        # 5e. --format f1|f2 shards run_proof to a single format while keeping
        #     the default (no --format) measuring all formats in the ledger.
        for only_fmt in ("f1", "f2"):
            log_path.unlink()
            mode_path.write_text("clean-pass", encoding="utf-8")
            r_fmt = subprocess.run(
                [sys.executable, "-I", str(repo / "scripts/ci/proof.py"), "run",
                 "--base", base_sha, "--out-dir", str(root / f"out-only-{only_fmt}"),
                 "--repo", str(fx), "--format", only_fmt],
                capture_output=True, text=True, check=False,
            )
            assert r_fmt.returncode == 0, f"--format {only_fmt} should exit 0: rc={r_fmt.returncode} stderr={r_fmt.stderr}"
            fmt_calls = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines()]
            seen_fmts = {
                c[c.index("--format") + 1]
                for c in fmt_calls
                if c[0] == "measure"
            }
            assert seen_fmts == {only_fmt}, f"--format {only_fmt} ran unexpected formats: {seen_fmts}"
            seen_cmp = {
                c[c.index("--variant") + 1].split(":", 1)[0]
                for c in fmt_calls
                if c[0] == "compare-profiles"
            }
            assert seen_cmp == {only_fmt}, f"--format {only_fmt} compared unexpected variants: {seen_cmp}"

    print("proof selftest: ok")
    return 0


def main(argv: List[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--selftest", action="store_true")
    sub = ap.add_subparsers(dest="cmd")

    p_scope = sub.add_parser("scope")
    p_scope.add_argument("--base", required=True)
    p_scope.add_argument("--only", default="")
    p_scope.add_argument("--repo", default=".")
    p_scope.add_argument("--tmp-dir", default=os.environ.get("RUNNER_TEMP") or os.environ.get("TMPDIR") or "/dev/shm")
    p_scope.add_argument("--github-output", default="")

    p_run = sub.add_parser("run")
    p_run.add_argument("--base", required=True)
    p_run.add_argument("--out-dir", required=True)
    p_run.add_argument("--repo", default=".")
    p_run.add_argument("--format", choices=("f1", "f2"), default=None)

    p_gate = sub.add_parser("gate")
    p_gate.add_argument("--proof-result", required=True)
    p_gate.add_argument("--pg18-tests", default="[]")
    p_gate.add_argument("--pg18-result", default="")
    p_gate.add_argument("--pg17-tests", default="[]")
    p_gate.add_argument("--pg17-result", default="")
    p_gate.add_argument("--pg19-tests", default="[]")
    p_gate.add_argument("--pg19-result", default="")
    p_gate.add_argument("--pg-arm-tests", default="[]")
    p_gate.add_argument("--pg-arm-result", default="")
    p_gate.add_argument("--cassert", default="[]")
    p_gate.add_argument("--cassert-result", default="")
    p_gate.add_argument("--sanitizers", default="false")
    p_gate.add_argument("--sanitizers-result", default="")

    args = ap.parse_args(argv)
    if args.selftest:
        return selftest(Path(__file__).resolve().parents[2])
    if args.cmd == "scope":
        res = compute_scope(Path(args.repo).resolve(), args.base, args.only, Path(args.tmp_dir))
        lines = [f"{k}={v}\n" for k, v in res.items()]
        if args.github_output:
            with open(args.github_output, "a", encoding="utf-8") as fh:
                fh.writelines(lines)
        else:
            sys.stdout.writelines(lines)
        return 0
    if args.cmd == "run":
        return run_proof(Path(args.repo).resolve(), args.base, Path(args.out_dir), fmt_filter=args.format)
    if args.cmd == "gate":
        errs = check_gate(
            args.proof_result,
            [
                ("pg18", args.pg18_tests != "[]", args.pg18_result),
                ("pg17", args.pg17_tests != "[]", args.pg17_result),
                ("pg19", args.pg19_tests != "[]", args.pg19_result),
                ("pg-arm", args.pg_arm_tests != "[]", args.pg_arm_result),
                ("cassert", args.cassert != "[]", args.cassert_result),
                ("sanitizers", args.sanitizers == "true", args.sanitizers_result),
            ],
        )
        for e in errs:
            print(f"proof gate FAIL: {e}", file=sys.stderr)
        return 1 if errs else 0
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
