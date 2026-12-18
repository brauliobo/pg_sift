#!/usr/bin/env bash
# Audit ambient format sensitivity in SQL tests and slope shard scheduling across
# paired (F2/F1) and standalone CI plans. Offline, no PostgreSQL server needed.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
T=$(mktemp -d "$([[ -d /dev/shm ]] && echo /dev/shm || echo "${TMPDIR:-/tmp}")/ambient-formats.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT

bad=0
fail() { echo "FAIL: ambient-formats: $*"; bad=1; }

# 1. Ambient format sensitivity analyzer + negative controls (before SET, after RESET,
#    after ROLLBACK / SET LOCAL, conditional ambient branch) + real pinned SQL checks.
python3 -I - "$REPO" "$T" <<'PY' || bad=1
import re
import sys
from pathlib import Path

repo = Path(sys.argv[1])
tmp = Path(sys.argv[2])

SET_RE = re.compile(
    r"^\s*SET\s+(?:(LOCAL|SESSION)\s+)?sift\.test_create_format1\s*(?:=|TO)\s*'?([a-z0-9_]+)'?\s*;?",
    re.I,
)
SET_CONFIG_RE = re.compile(
    r"set_config\s*\(\s*'sift\.test_create_format1'\s*,\s*'([^']+)'\s*,\s*(true|false)\s*\)",
    re.I,
)
RESET_RE = re.compile(
    r"^\s*RESET\s+(?:sift\.test_create_format1|ALL)\s*;?",
    re.I,
)
CURR_RE = re.compile(r"current_setting\s*\(\s*'sift\.test_create_format1'", re.I)
SIFT_OBJ_RE = re.compile(
    r"\bUSING\s+(?:sift_table|sift_col|sift_scope|sift_preagg)\b",
    re.I,
)
BEGIN_RE = re.compile(r"^\s*BEGIN\b", re.I)
COMMIT_RE = re.compile(r"^\s*(?:COMMIT|END)\b", re.I)
ROLLBACK_RE = re.compile(r"^\s*ROLLBACK\b(?!\s+TO\b)", re.I)
INCLUDE_RE = re.compile(r"^\s*\\ir?\s+", re.I)
IF_RE = re.compile(r"^\s*\\if\b", re.I)


def norm_bool(val):
    v = val.strip().lower()
    if v in ("on", "true", "1", "yes"):
        return "f1"
    if v in ("off", "false", "0", "no"):
        return "f2"
    return None


def analyze_sql(text):
    """Classify how a SQL script depends on the ambient sift.test_create_format1 GUC.

    Tracks explicit SET / SET LOCAL / set_config / RESET / BEGIN / COMMIT / ROLLBACK
    across statements and records the effective format state at each sift object DDL.
    """
    # state: "ambient", "f1", "f2", or "ambient_after_reset" / "ambient_after_rollback" / "ambient_after_local"
    session_state = "ambient"
    tx_state = None
    in_tx = False
    tx_had_local = False

    reasons = set()
    obj_states = []
    explicit_formats = set()

    for raw in text.splitlines():
        line = re.sub(r"--.*$", "", raw)
        if not line.strip():
            continue

        if INCLUDE_RE.match(line):
            reasons.add("has_include")
        if IF_RE.match(line) or CURR_RE.search(line):
            reasons.add("ambient_branch")

        if BEGIN_RE.match(line):
            in_tx = True
            tx_state = session_state
            tx_had_local = False
            continue
        if ROLLBACK_RE.match(line):
            if in_tx and tx_state != session_state:
                session_state = "ambient_after_rollback" if session_state == "ambient" else session_state
            elif in_tx and session_state == "ambient" and tx_state in ("f1", "f2"):
                session_state = "ambient_after_rollback"
            in_tx = False
            tx_state = None
            tx_had_local = False
            continue
        if COMMIT_RE.match(line):
            if in_tx:
                if tx_had_local:
                    if session_state == "ambient":
                        session_state = "ambient_after_local"
                elif tx_state is not None:
                    session_state = tx_state
            in_tx = False
            tx_state = None
            tx_had_local = False
            continue

        m_set = SET_RE.match(line)
        if m_set:
            scope = (m_set.group(1) or "SESSION").upper()
            fmt = norm_bool(m_set.group(2))
            if fmt:
                explicit_formats.add(fmt)
                if scope == "LOCAL":
                    if in_tx:
                        tx_state = fmt
                        tx_had_local = True
                else:
                    if in_tx:
                        tx_state = fmt
                    else:
                        session_state = fmt
            continue

        m_cfg = SET_CONFIG_RE.search(line)
        if m_cfg:
            fmt = norm_bool(m_cfg.group(1))
            is_local = m_cfg.group(2).lower() == "true"
            if fmt:
                explicit_formats.add(fmt)
                if is_local:
                    if in_tx:
                        tx_state = fmt
                        tx_had_local = True
                else:
                    if in_tx:
                        tx_state = fmt
                    else:
                        session_state = fmt
            # Do not continue: set_config may be inside a DO block that also checks current_setting

        if RESET_RE.match(line):
            if in_tx:
                tx_state = "ambient_after_reset"
            else:
                session_state = "ambient_after_reset"
            continue

        if SIFT_OBJ_RE.search(line):
            cur = tx_state if in_tx else session_state
            obj_states.append(cur)
            if cur == "ambient":
                reasons.add("before_set")
            elif cur == "ambient_after_reset":
                reasons.add("after_reset")
            elif cur == "ambient_after_rollback":
                reasons.add("after_rollback")
            elif cur == "ambient_after_local":
                reasons.add("after_set_local")

    # Classify
    ambient_hazards = reasons & {"before_set", "after_reset", "after_rollback", "after_set_local", "ambient_branch"}
    if ambient_hazards:
        kind = "ambient_dependent"
    elif "has_include" in reasons:
        kind = "include_review"
    elif explicit_formats == {"f1"} and obj_states and all(s == "f1" for s in obj_states):
        kind = "explicit_f1_only"
    elif explicit_formats == {"f1", "f2"}:
        kind = "mixed_format"
    else:
        kind = "other"

    return {
        "kind": kind,
        "reasons": sorted(reasons),
        "obj_states": obj_states,
        "explicit_formats": sorted(explicit_formats),
    }


# Negative controls: synthetic fixtures forcing format sensitivity
fixtures = [
    (
        "before_set",
        "CREATE TABLE t(id int) USING sift_table;\nSET sift.test_create_format1 = on;\n",
        "ambient_dependent",
        "before_set",
    ),
    (
        "after_reset_guc",
        "SET sift.test_create_format1 = on;\nCREATE TABLE t1(id int) USING sift_table;\nRESET sift.test_create_format1;\nCREATE TABLE t2(id int) USING sift_table;\n",
        "ambient_dependent",
        "after_reset",
    ),
    (
        "after_reset_all",
        "SET sift.test_create_format1 = on;\nCREATE INDEX i1 ON t USING sift_col (id);\nRESET ALL;\nCREATE INDEX i2 ON t USING sift_col (id);\n",
        "ambient_dependent",
        "after_reset",
    ),
    (
        "after_rollback",
        "BEGIN;\nSET sift.test_create_format1 = on;\nROLLBACK;\nCREATE TABLE t(id int) USING sift_table;\n",
        "ambient_dependent",
        "after_rollback",
    ),
    (
        "after_set_local",
        "BEGIN;\nSET LOCAL sift.test_create_format1 = on;\nCREATE TABLE t1(id int) USING sift_table;\nCOMMIT;\nCREATE TABLE t2(id int) USING sift_table;\n",
        "ambient_dependent",
        "after_set_local",
    ),
    (
        "ambient_branch",
        "SELECT NOT current_setting('sift.test_create_format1')::bool AS also_f2 \\gset\n\\if :also_f2\nSET sift.test_create_format1 = off;\n\\endif\nSET sift.test_create_format1 = on;\nCREATE INDEX i1 ON t USING sift_col (id);\n",
        "ambient_dependent",
        "ambient_branch",
    ),
    (
        "positive_explicit_f1",
        "SET sift.test_create_format1 = on;\nCREATE TABLE t(id int) USING sift_table;\nCREATE INDEX i1 ON t USING sift_col (id);\n",
        "explicit_f1_only",
        None,
    ),
]

fx_dir = tmp / "fixtures"
fx_dir.mkdir(parents=True, exist_ok=True)
errors = []
for name, body, want_kind, want_reason in fixtures:
    p = fx_dir / f"{name}.sql"
    p.write_text(body, encoding="utf-8")
    res = analyze_sql(p.read_text(encoding="utf-8"))
    if res["kind"] != want_kind:
        errors.append(f"fixture {name}: got kind={res['kind']} ({res}), want {want_kind}")
    if want_reason and want_reason not in res["reasons"]:
        errors.append(f"fixture {name}: missing reason {want_reason} in {res['reasons']}")

# Real pinned SQL tests
pinned_expected = {
    "test/sql/col/preagg/calendar.sql": ("explicit_f1_only", None),
    "test/sql/col/gorder/group/compact.sql": ("explicit_f1_only", None),
    "test/sql/col/gorder/layout.sql": ("explicit_f1_only", None),
    "test/sql/col/array/count.sql": ("ambient_dependent", "ambient_branch"),
    "test/sql/col/list_dir.sql": ("ambient_dependent", "ambient_branch"),
    "test/sql/col/scope/pairs/partial.sql": ("mixed_format", None),
    "test/sql/col/relcache_inval.sql": ("mixed_format", None),
}
for rel, (want_kind, want_reason) in pinned_expected.items():
    p = repo / rel
    if not p.is_file():
        errors.append(f"missing pinned SQL file: {rel}")
        continue
    res = analyze_sql(p.read_text(encoding="utf-8"))
    # Note: scope/pairs/partial checks current_setting('sift.test_create_format1', true) IS NOT NULL
    # purely as a release-library guard before unconditionally setting it to 'off', then switches on/off.
    if rel == "test/sql/col/scope/pairs/partial.sql":
        if sorted(res["explicit_formats"]) != ["f1", "f2"]:
            errors.append(f"{rel}: expected both f1 and f2 explicit transitions, got {res}")
        continue
    if res["kind"] != want_kind:
        errors.append(f"{rel}: got kind={res['kind']} ({res}), want {want_kind}")
    if want_reason and want_reason not in res["reasons"]:
        errors.append(f"{rel}: missing reason {want_reason} in {res['reasons']}")

if errors:
    for e in errors:
        print(f"FAIL: ambient-formats: {e}")
    sys.exit(1)
PY

# 2. Enumerate every numbered F2 slope shard by name (including shard 4) in paired
#    and standalone plans, verify 68-case disjoint partition via slope.py list, and
#    protect slope_exact, slope_order and compat/f1_slope from ever being skipped.
unset SIFT_CI_JOBS SIFT_CI_AFFECTED SIFT_CI_SHARD SIFT_FORMAT SIFT_CI_ASSERT

SLOPE_SHARDS=$(sed -n 's/^SLOPE_SHARDS=\([0-9][0-9]*\).*/\1/p' "$REPO/scripts/ci/plan.sh" | head -n 1)
if [[ -z $SLOPE_SHARDS ]] || (( SLOPE_SHARDS < 1 )); then
	fail "could not read SLOPE_SHARDS from scripts/ci/plan.sh"
fi

paired_f2=$(env SIFT_FORMAT=2 SIFT_CI_PG_MAJOR=18 FLAVOUR=18 "$REPO/scripts/ci.sh" --plan quick) || fail "paired F2 --plan quick failed"
paired_f1=$(env SIFT_FORMAT=1 SIFT_CI_PG_MAJOR=18 FLAVOUR=18 "$REPO/scripts/ci.sh" --plan quick) || fail "paired F1 --plan quick failed"
standalone_f2=$(env SIFT_FORMAT=2 SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_JOBS='^tap-shell-(mem/slope|compat/f1_slope)' "$REPO/scripts/ci.sh" --plan quick) || fail "standalone F2 slope plan failed"
standalone_f1=$(env SIFT_FORMAT=1 SIFT_CI_PG_MAJOR=18 FLAVOUR=18 SIFT_CI_JOBS='^tap-shell-(mem/slope|compat/f1_slope)' "$REPO/scripts/ci.sh" --plan quick) || fail "standalone F1 slope plan failed"

for (( k = 1; k <= SLOPE_SHARDS; k++ )); do
	want_id="tap-shell-mem/slope-$k"
	want_env="MEM_SLOPE_SHARD=$k/$SLOPE_SHARDS"
	grep -qE "^${want_id} .* ${want_env} .* tap mem/slope( |$)" <<<"$paired_f2" ||
		fail "paired F2 plan missing numbered shard $want_id ($want_env)"
	grep -qE "^${want_id} .* ${want_env} .* tap mem/slope( |$)" <<<"$standalone_f2" ||
		fail "standalone F2 plan missing numbered shard $want_id ($want_env)"
done

grep -q 'sift\.test_create_format1 = off' "$REPO/test/t/mem/slope.sh" ||
	fail "test/t/mem/slope.sh no longer forces sift.test_create_format1 = off"
grep -q 'sift\.test_create_format1 = on' "$REPO/test/t/compat/f1_slope.sh" ||
	fail "test/t/compat/f1_slope.sh no longer sets sift.test_create_format1 = on"

# Protected slope controls: never skipped in format1-skip.txt and present in all four plans.
for ctrl in tap-shell-mem/slope_exact tap-shell-mem/slope_order tap-shell-compat/f1_slope; do
	grep -qE "^${ctrl} " <<<"$paired_f2" || fail "paired F2 plan missing protected control $ctrl"
	grep -qE "^${ctrl} " <<<"$paired_f1" || fail "paired F1 plan missing protected control $ctrl"
	grep -qE "^${ctrl} " <<<"$standalone_f2" || fail "standalone F2 plan missing protected control $ctrl"
	grep -qE "^${ctrl} " <<<"$standalone_f1" || fail "standalone F1 plan missing protected control $ctrl"
done

# Verify actual slope.py sharding partition (68 F2 cases across SLOPE_SHARDS, 0 drops/dups),
# format1-skip.txt protection negative controls, and exact skip entry resolution.
python3 -I - "$REPO" "$SLOPE_SHARDS" "$T" <<'PY' || bad=1
import subprocess
import sys
from pathlib import Path

repo = Path(sys.argv[1])
n_shards = int(sys.argv[2])
tmp = Path(sys.argv[3])

f2_cases = [
    l.split("\t")[0]
    for l in (repo / "test/mem/slope.tsv").read_text(encoding="utf-8").splitlines()
    if l.strip() and not l.startswith("#")
]
f1_cases = [
    l.split("\t")[0]
    for l in (repo / "test/mem/slope-f1.tsv").read_text(encoding="utf-8").splitlines()
    if l.strip() and not l.startswith("#")
]

errors = []
if len(f2_cases) != 68 or len(set(f2_cases)) != 68:
    errors.append(f"expected 68 unique F2 slope cases, got {len(f2_cases)}")
if len(f1_cases) < 4 or len(set(f1_cases)) != len(f1_cases):
    errors.append(f"expected >=4 unique F1 slope cases, got {f1_cases}")

seen = {}
for k in range(1, n_shards + 1):
    p = subprocess.run(
        [sys.executable, "-I", str(repo / "scripts/mem/slope.py"), "list", "--shard", f"{k}/{n_shards}"],
        capture_output=True,
        text=True,
        check=True,
    )
    names = [l.strip() for l in p.stdout.splitlines() if l.strip()]
    if not names:
        errors.append(f"slope shard {k}/{n_shards} is empty")
    for name in names:
        if name in seen:
            errors.append(f"slope case {name} duplicated in shards {seen[name]} and {k}")
        seen[name] = k

missing = set(f2_cases) - set(seen)
extra = set(seen) - set(f2_cases)
if missing:
    errors.append(f"slope shards miss cases: {sorted(missing)}")
if extra:
    errors.append(f"slope shards have unknown cases: {sorted(extra)}")


def parse_skip_file(path):
    exact = set()
    prefixes = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        for tok in line.split():
            if tok.endswith("*"):
                prefixes.append(tok[:-1])
            else:
                exact.add(tok)
    return exact, prefixes


def matches_skip(job_id, exact, prefixes):
    if job_id in exact:
        return True
    return any(job_id.startswith(p) for p in prefixes)


protected = [
    "tap-shell-mem/slope_exact",
    "tap-shell-mem/slope_order",
    "tap-shell-compat/f1_slope",
]

skip_path = repo / "scripts/ci/format1-skip.txt"
exact, prefixes = parse_skip_file(skip_path)
for ctrl in protected:
    if matches_skip(ctrl, exact, prefixes):
        errors.append(f"format1-skip.txt skips protected control {ctrl}")

# Negative control: ensure wildcard without hyphen or explicit protected control is caught
bad_skip = tmp / "bad-skip.txt"
for bad_entry in ("tap-shell-mem/slope*", "tap-shell-mem/slope_exact", "tap-shell-mem/slope_order", "tap-shell-compat/f1_slope"):
    bad_skip.write_text(f"{bad_entry}\n", encoding="utf-8")
    b_exact, b_pref = parse_skip_file(bad_skip)
    if not any(matches_skip(ctrl, b_exact, b_pref) for ctrl in protected):
        errors.append(f"negative control failed: {bad_entry} did not trigger protection check")

# Exact installcheck-* skip entries must resolve to real test/sql/*.sql files
for tok in sorted(exact):
    if tok.startswith("installcheck-"):
        stem = tok[len("installcheck-"):]
        if not (repo / "test/sql" / f"{stem}.sql").is_file():
            errors.append(f"format1-skip.txt has unresolvable exact SQL entry: {tok}")

if errors:
    for e in errors:
        print(f"FAIL: ambient-formats: {e}")
    sys.exit(1)
PY

(( bad )) || echo "ambient-formats: ok"
exit "$bad"
