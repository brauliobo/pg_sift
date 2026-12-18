#!/usr/bin/env python3
"""CI coverage-equivalence proof helper (scope detection, PG18 runner, gate check).

Subcommands:
  scope --base REF [--only REGEX] [--repo DIR] [--tmp-dir DIR] [--github-output FILE]
  run   --base REF --out-dir DIR [--repo DIR]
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


def run_proof(repo: Path, base: str, out_dir: Path) -> int:
    """Build/validate the case ledger and run the PG18 instrumented comparison."""
    out_dir.mkdir(parents=True, exist_ok=True)
    ledger_path = out_dir / "case-ledger.json"
    subprocess.run(
        [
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
        ],
        check=True,
    )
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
    old_sql = sorted({r["old_case"][4:] for r in ledger.get("rows", []) if str(r.get("old_case", "")).startswith("sql:")})
    new_sql = sorted({r["new_case"][4:] for r in ledger.get("rows", []) if str(r.get("new_case", "")).startswith("sql:")})
    if not old_sql:
        return 0
    if not new_sql:
        print("proof: dropped survivor: old SQL cases have no surviving successor", file=sys.stderr)
        return 1
    formats = sorted({
        str(r.get("variant", "f2:default")).split(":", 1)[0]
        for r in ledger.get("rows", [])
        if str(r.get("old_case", "")).startswith("sql:")
    })
    base_wt = out_dir / "base-wt"
    _git(repo, "worktree", "add", "--detach", str(base_wt), base)
    try:
        for fmt in formats:
            old_dir = out_dir / f"old-{fmt}"
            new_dir = out_dir / f"new-{fmt}"
            subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(repo / "scripts/ci/coverage-equivalence.py"),
                    "measure",
                    "--repo",
                    str(base_wt),
                    "--out-dir",
                    str(old_dir),
                    "--cache-dir",
                    str(out_dir / f"cache-old-{fmt}"),
                    "--tmp-dir",
                    str(out_dir / f"tmp-old-{fmt}"),
                    "--format",
                    fmt,
                    *old_sql,
                ],
                check=True,
            )
            subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(repo / "scripts/ci/coverage-equivalence.py"),
                    "measure",
                    "--repo",
                    str(repo),
                    "--out-dir",
                    str(new_dir),
                    "--cache-dir",
                    str(out_dir / f"cache-new-{fmt}"),
                    "--tmp-dir",
                    str(out_dir / f"tmp-new-{fmt}"),
                    "--format",
                    fmt,
                    *new_sql,
                ],
                check=True,
            )
            subprocess.run(
                [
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
                    "--enforce",
                ],
                check=True,
            )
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

        # 3. Exact move to surviving F1-eligible location populates proof_survivors
        (fx / "test/sql/agg/demo_surv.sql").write_text("SELECT 1;\n", encoding="utf-8")
        (fx / "test/expected/agg/demo_surv.out").write_text(" ?column? \n----------\n        1\n(1 row)\n", encoding="utf-8")
        _git(fx, "add", "-A", env=git_env)
        _git(fx, "commit", "-q", "-m", "move", env=git_env)
        s_move = compute_scope(fx, base_sha, "", root)
        assert s_move["proof"] == "true" and "installcheck-agg/demo_surv" in s_move["proof_survivors"], f"missing survivor: {s_move}"

        # 4. Gate enforcement: missing/skipped proof or affected native job fails
        assert check_gate("skipped", [("pg18", True, "success")]), "skipped proof must fail gate"
        assert check_gate("success", [("pg18", True, "skipped")]), "skipped scheduled pg18 must fail gate"
        assert check_gate("success", [("sanitizers", True, "failure")]), "failed sanitizers must fail gate"
        assert not check_gate("success", [("pg18", True, "success"), ("pg17", False, "skipped")]), "valid gate should pass"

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
        return run_proof(Path(args.repo).resolve(), args.base, Path(args.out_dir))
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
