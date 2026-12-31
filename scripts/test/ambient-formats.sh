#!/usr/bin/env bash
# Audit slope shard scheduling across paired (F2/F1) and standalone CI plans,
# and protect slope controls and exact SQL entries in format1-skip.txt. Offline, no PostgreSQL server needed.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
T=$(mktemp -d "$([[ -d /dev/shm ]] && echo /dev/shm || echo "${TMPDIR:-/tmp}")/ambient-formats.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT

bad=0
fail() { echo "FAIL: ambient-formats: $*"; bad=1; }

# Enumerate every numbered F2 slope shard by name (including shard 4) in paired
# and standalone plans, verify 68-case disjoint partition via slope.py list, and
# protect slope_exact, slope_order and compat/f1_slope from ever being skipped.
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
if len(f2_cases) != 73 or len(set(f2_cases)) != 73:
    errors.append(f"expected 73 unique F2 slope cases, got {len(f2_cases)}")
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
    sys.path.insert(0, str(repo / "scripts/lib"))
    from fragments import read_fragments
    exact = set()
    prefixes = []
    for line in read_fragments(path).splitlines():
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
