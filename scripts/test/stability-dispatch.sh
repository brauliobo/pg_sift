#!/usr/bin/env bash
# Offline verification of stability dispatch, budget lookup, seed rotation and regress sharding.
#
#   scripts/test/stability-dispatch.sh
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d "${SIFT_TMP:-${TMPDIR:-/tmp}}/stability-dispatch.XXXXXX") || exit 1
fail=0 pm=
trap '[[ -z $pm ]] || kill "$pm" 2>/dev/null; rm -rf "$tmp"' EXIT

ok() { :; }
bad() { echo "FAIL: $*" >&2; fail=1; }

# 1. Dry-expand all 27 steps and check unique labels, budget lookups and limits.
list0=$("$REPO/scripts/run/stability.sh" --round 0 --list) || bad "stability.sh --list failed"
mapfile -t rows < <(printf '%s\n' "$list0" | tail -n +2)
(( ${#rows[@]} == 27 )) || bad "expected 27 stability steps, got ${#rows[@]}"

declare -A seen_step=()
regress_labels=()
for line in "${rows[@]}"; do
	read -r step budget _est _secs cmd <<<"$line"
	[[ -n ${seen_step[$step]:-} ]] && bad "duplicate step label: $step"
	seen_step[$step]=1
	if ! lim=$("$REPO/scripts/run/budget.sh" limits "$budget" 2>/dev/null); then
		bad "budget lookup failed for step '$step' (key '$budget')"
	else
		read -r wall mb <<<"$lim"
		[[ $wall =~ ^[1-9][0-9]*$ && $mb =~ ^[1-9][0-9]*$ ]] || bad "non-runnable budget '$lim' for $step ($budget)"
	fi
	if [[ $budget == regress:shard ]]; then
		regress_labels+=("$step")
		[[ $wall == 1800 && $mb == 2000 ]] || bad "regress:shard limits changed: $wall $mb"
		[[ $cmd == *"--shard "* ]] || bad "regress step '$step' does not use --shard: $cmd"
	fi
done

sorted_regress=$(printf '%s\n' "${regress_labels[@]}" | LC_ALL=C sort | paste -sd, -)
[[ $sorted_regress == "regress-1,regress-2,regress-3,regress-4" ]] || bad "regress labels changed: $sorted_regress"

gate_lim=$("$REPO/scripts/run/budget.sh" limits gate:stability 2>/dev/null)
[[ $gate_lim == "2700 3072" ]] || bad "gate:stability limits changed: $gate_lim"

# 2. Verify full offline seed rotation across all 10 pools.
python3 -I - "$REPO" <<'PY' || fail=1
import re, subprocess, sys

repo = sys.argv[1]
plan = open(f"{repo}/scripts/run/stability.tsv").read()

pools = {}
for line in plan.splitlines():
    if line.startswith("@pool\t"):
        _, key, spec = line.split("\t")
        seeds = []
        for part in spec.split(","):
            if "-" in part:
                a, b = map(int, part.split("-", 1))
                seeds.extend(range(a, b + 1))
            else:
                seeds.append(int(part))
        pools[key] = seeds

assert len(pools) == 10, f"expected 10 pools, got {len(pools)}"

slot_info = {}
for line in plan.splitlines():
    if not line or line.startswith(("#", "@")):
        continue
    step, _, _, _, cmd = line.split("\t", 4)
    for key, cnt, slot in set(re.findall(r"\{seeds:([a-z0-9-]+):([0-9]+):([0-9]+)\}", cmd)):
        slot_info.setdefault(key, {})[int(slot)] = (step, int(cnt))

rounds = {}
for r in range(5):
    out = subprocess.check_output([f"{repo}/scripts/run/stability.sh", "--round", str(r), "--list"], text=True)
    rounds[r] = {}
    for line in out.splitlines()[1:]:
        parts = line.split(None, 4)
        rounds[r][parts[0]] = parts[4]

for key, expected_seeds in pools.items():
    slots = slot_info[key]
    n_slots = len(slots)
    count = next(iter(slots.values()))[1]
    assert len(expected_seeds) % (n_slots * count) == 0, f"pool {key}: uneven rotation"
    period = len(expected_seeds) // (n_slots * count)
    seen = []
    for r in range(period):
        for slot in range(n_slots):
            step, cnt = slots[slot]
            cmd = rounds[r][step]
            m = re.search(r"(?:--seeds |SEEDS=)([0-9,]+)", cmd)
            assert m, f"no seeds found in {step} round {r}: {cmd}"
            vals = [int(x) for x in m.group(1).split(",")]
            assert len(vals) == cnt, f"pool {key} step {step} expected {cnt} seeds, got {len(vals)}"
            seen.extend(vals)
    assert sorted(seen) == sorted(expected_seeds), f"pool {key}: rotation mismatch ({len(seen)} vs {len(expected_seeds)})"
    # Wrap-around check: round period matches round 0
    for slot in range(n_slots):
        step, _ = slots[slot]
        assert rounds[period][step] == rounds[0][step], f"pool {key} step {step} did not wrap at round {period}"
PY

# 3. Verify 4 disjoint shards cover testing and release inventories exactly once (including nested SQL).
for mode in testing release; do
	if [[ $mode == testing ]]; then testing_val=1; else testing_val=; fi
	SIFT_TESTING=$testing_val "$REPO/scripts/pgtest.sh" regress --list >"$tmp/$mode.all" 2>"$tmp/$mode.err" || {
		bad "pgtest.sh regress --list ($mode) failed: $(cat "$tmp/$mode.err")"
		continue
	}
	: >"$tmp/$mode.union"
	for s in 1 2 3 4; do
		SIFT_TESTING=$testing_val "$REPO/scripts/pgtest.sh" regress --shard "$s/4" --list >"$tmp/$mode.s$s" 2>"$tmp/$mode.s$s.err" || {
			bad "pgtest.sh regress --shard $s/4 --list ($mode) failed: $(cat "$tmp/$mode.s$s.err")"
			continue
		}
		grep -q '/' "$tmp/$mode.s$s" || bad "$mode shard $s/4 has no nested SQL paths"
		cat "$tmp/$mode.s$s" >>"$tmp/$mode.union"
	done
	total_union=$(wc -l <"$tmp/$mode.union")
	unique_union=$(LC_ALL=C sort -u "$tmp/$mode.union" | wc -l)
	(( total_union == unique_union )) || bad "$mode shards overlap ($total_union total vs $unique_union unique)"
	if ! diff -u "$tmp/$mode.all" <(LC_ALL=C sort "$tmp/$mode.union") >"$tmp/$mode.diff"; then
		bad "$mode shard union differs from unsharded inventory"
		head -n 20 "$tmp/$mode.diff" >&2
	fi
done

if [[ -s $tmp/testing.all && -s $tmp/release.all ]]; then
	n_test=$(wc -l <"$tmp/testing.all")
	n_rel=$(wc -l <"$tmp/release.all")
	(( n_test > n_rel && n_rel > 0 )) || bad "expected release ($n_rel) < testing ($n_test)"
fi

# 4. Stubbed pg_regress: compare expanded argv vs unsharded, empty-shard control, and preinstall grouping order.
bin=$tmp/bin calls=$tmp/calls
DLSUFFIX=.so; [[ $(uname) != Darwin ]] || DLSUFFIX=.dylib
mkdir -p "$bin" "$tmp/cluster/data" "$tmp/cluster/sock" "$tmp/cluster/root/stub" "$tmp/pgxs/src/makefiles" "$tmp/pgxs/src/test/regress"
printf '\177ELF\0%s\0' "$("$REPO/scripts/build/id.sh" "$REPO")" >"$tmp/cluster/root/stub/pg_sift$DLSUFFIX"
: >"$tmp/cluster/postgres.log"
sleep 300 & pm=$!
echo "$pm" >"$tmp/cluster/data/postmaster.pid"
echo 18 >"$tmp/cluster/data/PG_VERSION"

cat >"$bin/pg_config" <<EOF
#!/usr/bin/env bash
case \$1 in --version) echo "PostgreSQL 18.0" ;; --pgxs) echo "$tmp/pgxs/src/makefiles/pgxs.mk" ;; *) echo /stub ;; esac
EOF
cat >"$bin/initdb" <<'EOF'
#!/usr/bin/env bash
dir=
while (( $# )); do
	if [[ $1 == -D ]]; then dir=$2; shift 2; else shift; fi
done
[[ -z $dir ]] || mkdir -p "$dir"
EOF
printf '#!/usr/bin/env bash\nexit 0\n' | tee "$bin/pg_isready" "$bin/psql" "$bin/dropdb" >/dev/null

cat >"$tmp/pgxs/src/test/regress/pg_regress" <<'EOF'
#!/usr/bin/env bash
out= tests=()
for a; do case $a in --outputdir=*) out=${a#*=} ;; --*) ;; *) tests+=("$a") ;; esac; done
printf '%s\n' "${tests[*]}" >>"$STUB_CALLS"
mkdir -p "$out"
: >"$out/regression.out"
: >"$out/regression.diffs"
exit 0
EOF
chmod +x "$bin"/* "$tmp/pgxs/src/test/regress/pg_regress"

# Nested 3-file fixture across 4 shards: shard 4/4 is empty and must NOT invoke pg_regress.
fx=$tmp/fixture
mkdir -p "$fx/sql/sub" "$fx/sql/deep"
touch "$fx/sql/sub/a.sql" "$fx/sql/sub/b.sql" "$fx/sql/deep/c.sql"

run_stub_regress() {
	: >"$calls"
	env -u SIFT_ROOT -u SIFT_INITDB_TEMPLATE PATH="$bin:$PATH" SIFT_TMP="$tmp/cluster" SIFT_PORT=56100 SIFT_REGRESS_JOBS=1 STUB_CALLS="$calls" "$@" >"$tmp/stub.out" 2>&1
}

run_stub_regress SIFT_REGRESS_DIR="$fx" "$REPO/scripts/pgtest.sh" regress || bad "stub unsharded regress failed"
unsharded_argv=$(paste -sd' ' "$calls")
[[ $unsharded_argv == "deep/c sub/a sub/b" ]] || bad "unexpected unsharded argv: '$unsharded_argv'"

shard_collected=()
for s in 1 2 3; do
	run_stub_regress SIFT_REGRESS_DIR="$fx" "$REPO/scripts/pgtest.sh" regress --shard "$s/4" || bad "stub shard $s/4 failed"
	n_calls=$(wc -l <"$calls")
	(( n_calls == 1 )) || bad "shard $s/4 expected 1 pg_regress call, got $n_calls"
	shard_collected+=("$(cat "$calls")")
done
[[ "${shard_collected[*]}" == "$unsharded_argv" ]] || bad "sharded argv '${shard_collected[*]}' != unsharded '$unsharded_argv'"

# Empty-shard control: shard 4/4 of 3 tests must dispatch 0 pg_regress calls and succeed.
run_stub_regress SIFT_REGRESS_DIR="$fx" "$REPO/scripts/pgtest.sh" regress --shard 4/4 || bad "empty shard 4/4 exited non-zero"
empty_calls=$(wc -l <"$calls")
(( empty_calls == 0 )) || bad "empty shard 4/4 dispatched $empty_calls pg_regress call(s): $(cat "$calls")"

# Preinstall grouping happens after sharding: mixed real-repo list splits each shard into preinstall + clean calls.
mixed=(agg/empty_scalar agg/shape_widths bm25/reference core/ext_recreate)
run_stub_regress "$REPO/scripts/pgtest.sh" regress --shard 1/2 "${mixed[@]}" || bad "mixed shard 1/2 failed"
s1_calls=$(paste -sd'|' "$calls")
[[ $s1_calls == "agg/empty_scalar|bm25/reference" ]] || bad "mixed shard 1/2 expected 'agg/empty_scalar|bm25/reference', got '$s1_calls'"
run_stub_regress "$REPO/scripts/pgtest.sh" regress --shard 2/2 "${mixed[@]}" || bad "mixed shard 2/2 failed"
s2_calls=$(paste -sd'|' "$calls")
[[ $s2_calls == "agg/shape_widths|core/ext_recreate" ]] || bad "mixed shard 2/2 expected 'agg/shape_widths|core/ext_recreate', got '$s2_calls'"

# 5. Failing step status and stale budget ID rejection in stability.sh (offline, cluster=0).
marker=$tmp/stale-ran
cat >"$tmp/plan-fail.tsv" <<EOF
good-step	regress:shard	0	10	true
bad-step	regress:shard	0	20	exit 7
stale-step	tap:stale_missing_id	0	15	touch "$marker"
EOF

PATH=$bin:$PATH STABILITY_PLAN=$tmp/plan-fail.tsv STABILITY_TMP=$tmp/stab-run \
	"$REPO/scripts/run/stability.sh" --round 0 --lanes 1 --no-install >"$tmp/stab.out" 2>&1
stab_rc=$?
(( stab_rc != 0 )) || bad "stability.sh passed despite failing and stale steps"
[[ ! -e $marker ]] || bad "stale budget ID step executed its command"
grep -q 'bad-step FAILED rc=7' "$tmp/stab.out" || bad "stability.sh did not report bad-step rc=7"
grep -q 'stale-step FAILED rc=2' "$tmp/stab.out" || bad "stability.sh did not report stale-step rc=2"
grep -qE '^good-step[[:space:]]+0[[:space:]]' "$tmp/stab.out" || bad "stability.sh did not record good-step rc=0"

if (( fail == 0 )); then
	echo "stability-dispatch ok: 27 steps, 10 seed pools, 4 disjoint shards (testing/release + empty control), failing step status"
fi
exit "$fail"
