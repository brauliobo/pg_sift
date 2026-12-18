#!/usr/bin/env bash
# Selftest for lifecycle evidence verification, canonical 13-ID manifest,
# provenance-checked reuse, affected-plan independence, and fast-gate separation.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
base_tmp=${TMPDIR:-/tmp}
if [[ -d /dev/shm && -w /dev/shm ]]; then
	# Prefer tmpfs when executable; Docker mounts /dev/shm noexec.
	probe=$(mktemp /dev/shm/lifecycle-probe.XXXXXX) && printf '#!/usr/bin/env bash\nexit 0\n' >"$probe" && chmod +x "$probe"
	if "$probe" 2>/dev/null; then base_tmp=/dev/shm; fi
	rm -f "$probe"
fi
T=$(mktemp -d "$base_tmp/lifecycle-results.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT

bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

LIFECYCLE="$REPO/scripts/run/lifecycle.sh"

WANT_MANIFEST=$'sql\tcol/f2/derived_delta_locality\tderived_delta_locality\nsql\tcol/f2/compact_light_cycles\tcompact_light_cycles\nsql\tcompat/f1/mixed_planning_budget\tmixed_planning_budget\nsql\tcompat/f1/mixed_dependency_lifecycle\tmixed_dependency_lifecycle\nisolation\tcol/f2/build_progress_live\tbuild_progress_live\ntap\tcol/f2/locate_manifest_churn\tlocate_manifest_churn\ntap\tmaint/drop_index_yield\tdrop_index_yield\ntap\tmaint/async_disable_running\tasync_disable_running\ntap\tcol/f2/scope_parallel_memory\tscope_parallel_memory\ntap\tmaint/progress_live\tprogress_live\ntap\tcol/f2/maintenance_fanout\tmaintenance_fanout\nscaling\tcache_eviction\tcache_eviction\nscaling\tsensitivity\tsensitivity'

WANT_EVIDENCE=$'{"pg":18,"invariant":"derived_delta_locality","status":"pass"}\n{"pg":18,"invariant":"compact_light_cycles","status":"pass"}\n{"pg":18,"invariant":"mixed_planning_budget","status":"pass"}\n{"pg":18,"invariant":"mixed_dependency_lifecycle","status":"pass"}\n{"pg":18,"invariant":"build_progress_live","status":"pass"}\n{"pg":18,"invariant":"locate_manifest_churn","status":"pass"}\n{"pg":18,"invariant":"drop_index_yield","status":"pass"}\n{"pg":18,"invariant":"async_disable_running","status":"pass"}\n{"pg":18,"invariant":"scope_parallel_memory","status":"pass"}\n{"pg":18,"invariant":"progress_live","status":"pass"}\n{"pg":18,"invariant":"maintenance_fanout","status":"pass"}\n{"pg":18,"invariant":"cache_eviction","status":"pass"}\n{"pg":18,"invariant":"sensitivity","status":"pass"}'

# 1. Canonical 13 ordered IDs defined once via --list
got_manifest=$("$LIFECYCLE" --list 2>/dev/null || true)
if [[ $got_manifest != "$WANT_MANIFEST" ]]; then
	fail "--list does not emit the 13 canonical ordered lifecycle IDs"
fi

# 2. --verify positive and negative controls (missing, duplicated, reordered, skipped, wrong pg)
printf '%s\n' "$WANT_EVIDENCE" >"$T/valid.jsonl"
"$LIFECYCLE" --verify "$T/valid.jsonl" || fail "--verify rejected valid 13-record evidence"

if "$LIFECYCLE" --verify "$T/does-not-exist.jsonl" 2>/dev/null; then
	fail "--verify accepted missing file"
fi
: >"$T/empty.jsonl"
if "$LIFECYCLE" --verify "$T/empty.jsonl" 2>/dev/null; then
	fail "--verify accepted empty file"
fi
head -n 12 "$T/valid.jsonl" >"$T/missing.jsonl"
if "$LIFECYCLE" --verify "$T/missing.jsonl" 2>/dev/null; then
	fail "--verify accepted 12-record (missing) evidence"
fi
{ cat "$T/valid.jsonl"; tail -n 1 "$T/valid.jsonl"; } >"$T/dup14.jsonl"
if "$LIFECYCLE" --verify "$T/dup14.jsonl" 2>/dev/null; then
	fail "--verify accepted 14-record (duplicated) evidence"
fi
{ head -n 1 "$T/valid.jsonl"; head -n 1 "$T/valid.jsonl"; tail -n +3 "$T/valid.jsonl"; } >"$T/dup13.jsonl"
if "$LIFECYCLE" --verify "$T/dup13.jsonl" 2>/dev/null; then
	fail "--verify accepted 13-record evidence with duplicate replacing another"
fi
{ sed -n '2p' "$T/valid.jsonl"; sed -n '1p' "$T/valid.jsonl"; tail -n +3 "$T/valid.jsonl"; } >"$T/reordered.jsonl"
if "$LIFECYCLE" --verify "$T/reordered.jsonl" 2>/dev/null; then
	fail "--verify accepted reordered evidence"
fi
sed 's/"status":"pass"/"status":"skip"/' "$T/valid.jsonl" >"$T/skipped.jsonl"
if "$LIFECYCLE" --verify "$T/skipped.jsonl" 2>/dev/null; then
	fail "--verify accepted skipped status"
fi
sed '1s/"pg":18/"pg":17/' "$T/valid.jsonl" >"$T/pg17.jsonl"
if "$LIFECYCLE" --verify "$T/pg17.jsonl" 2>/dev/null; then
	fail "--verify accepted PG 17 record"
fi

# 3. Synthetic repo fixture for end-to-end provenance & reuse checks (no PG server)
FX="$T/fx"
mkdir -p "$FX/scripts/run" "$FX/scripts/build" "$FX/test/scaling" "$T/bin"
cp "$LIFECYCLE" "$FX/scripts/run/lifecycle.sh"
cp "$REPO/scripts/build/sha256.sh" "$FX/scripts/build/sha256.sh"
chmod +x "$FX/scripts/run/lifecycle.sh" "$FX/scripts/build/sha256.sh"

cat >"$T/bin/pg_config" <<'EOF'
#!/usr/bin/env bash
if [[ ${1:-} == --version ]]; then
	echo "${STUB_PG_VERSION:-PostgreSQL 18.7}"
else
	echo "/usr/bin"
fi
EOF
chmod +x "$T/bin/pg_config"

cat >"$FX/scripts/pgtest.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mode=$1
shift
echo "pgtest $mode $*" >>"${STUB_CALLS:?}"
if [[ $mode == regress ]]; then
	i=0
	for t; do
		i=$((i + 1))
		if [[ ${STUB_SQL_MODE:-ok} == missing && $i == 2 ]]; then
			continue
		fi
		echo "ok $i - $t 10 ms"
		if [[ ${STUB_SQL_MODE:-ok} == dup && $i == 1 ]]; then
			echo "ok $i - $t 10 ms"
		fi
	done
elif [[ $mode == tap ]]; then
	for t; do
		echo "test/t/$t.sh .."
		if [[ ${STUB_TAP_MODE:-ok} == skip ]]; then
			echo "ok 1 # skip simulated skip"
		elif [[ ${STUB_TAP_MODE:-ok} == zero ]]; then
			echo "1..0 # SKIP all skipped"
		else
			echo "ok 1 - $t"
			echo "1..1"
		fi
	done
fi
EOF
chmod +x "$FX/scripts/pgtest.sh"

cat >"$FX/scripts/run/isolation.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "isolation $*" >>"${STUB_CALLS:?}"
if [[ ${STUB_ISO_MODE:-ok} == missing ]]; then
	echo "1..0"
else
	echo "ok 1 - $1 10 ms"
fi
EOF
chmod +x "$FX/scripts/run/isolation.sh"

cat >"$FX/test/scaling/Makefile" <<'EOF'
all:
	@mkdir -p "$(OUT)"
	@printf '%s\n' '#!/usr/bin/env bash' 'echo "scaling $$*" >>"$${STUB_CALLS:?}"' >"$(OUT)/check_scaling_c"
	@chmod +x "$(OUT)/check_scaling_c"
EOF

git -C "$FX" init -q
git -C "$FX" -c user.name='Test User' -c user.email='test@example.com' add .
git -C "$FX" -c user.name='Test User' -c user.email='test@example.com' commit -q -m 'fixture: init'

run_fx() {
	local outdir=$1
	shift
	mkdir -p "$outdir"
	: >"$outdir/calls.log"
	env PATH="$T/bin:$PATH" \
		SIFT_TMP="$outdir" \
		STUB_CALLS="$outdir/calls.log" \
		"$@" \
		"$FX/scripts/run/lifecycle.sh" >"$outdir/run.log" 2>&1
}

# 3a. Fresh run produces valid evidence + provenance and executes all 4 harnesses
if ! run_fx "$T/run1"; then
	fail "fresh fixture run failed: $(cat "$T/run1/run.log")"
else
	"$FX/scripts/run/lifecycle.sh" --verify "$T/run1/lifecycle/invariants.jsonl" ||
		fail "fresh fixture run failed --verify"
	[[ -s $T/run1/lifecycle/provenance.tsv ]] ||
		fail "fresh fixture run did not write provenance.tsv"
	[[ $(wc -l <"$T/run1/calls.log") == 5 ]] ||
		fail "fresh fixture run expected 5 harness calls, got $(wc -l <"$T/run1/calls.log")"
fi

# 3b. Identical provenance reuses all 13 records without re-executing harnesses
if [[ -s $T/run1/lifecycle/provenance.tsv ]]; then
	if ! run_fx "$T/run2" SIFT_LIFECYCLE_REUSE_DIR="$T/run1/lifecycle"; then
		fail "identical-provenance reuse run failed: $(cat "$T/run2/run.log")"
	else
		"$FX/scripts/run/lifecycle.sh" --verify "$T/run2/lifecycle/invariants.jsonl" ||
			fail "reused evidence failed --verify"
		[[ $(wc -l <"$T/run2/calls.log") == 0 ]] ||
			fail "identical-provenance reuse still executed harnesses: $(cat "$T/run2/calls.log")"
	fi

	# 3c. Negative reuse controls: each provenance mismatch must refuse reuse and re-execute
	check_reuse_rejected() {
		local label=$1 mut=$2
		shift 2
		local rdir="$T/reuse-$label"
		mkdir -p "$rdir/src"
		cp "$T/run1/lifecycle/invariants.jsonl" "$rdir/src/invariants.jsonl"
		eval "$mut" <"$T/run1/lifecycle/provenance.tsv" >"$rdir/src/provenance.tsv"
		if ! run_fx "$rdir/out" SIFT_LIFECYCLE_REUSE_DIR="$rdir/src" "$@"; then
			fail "reuse-$label run failed instead of falling back to independent execution: $(cat "$rdir/out/run.log")"
			return
		fi
		"$FX/scripts/run/lifecycle.sh" --verify "$rdir/out/lifecycle/invariants.jsonl" ||
			fail "reuse-$label produced invalid evidence"
		if [[ $(wc -l <"$rdir/out/calls.log") == 0 ]]; then
			fail "reuse-$label reused mismatched/corrupt provenance instead of re-executing"
		fi
	}

	# Stale revision (both via --verify --provenance and via reuse fallback)
	sed 's/:clean\t/:deadbeef\t/' <"$T/run1/lifecycle/provenance.tsv" >"$T/stale-prov.tsv"
	if "$FX/scripts/run/lifecycle.sh" --verify "$T/run1/lifecycle/invariants.jsonl" --provenance "$T/stale-prov.tsv" 2>/dev/null; then
		fail "--verify --provenance accepted stale revision"
	fi
	"$FX/scripts/run/lifecycle.sh" --verify "$T/run1/lifecycle/invariants.jsonl" --provenance "$T/run1/lifecycle/provenance.tsv" ||
		fail "--verify --provenance rejected matching provenance"

	check_reuse_rejected stale-rev "sed 's/:clean\t/:deadbeef\t/'"
	# Wrong PG major
	check_reuse_rejected wrong-pg "awk -F'\t' -v OFS='\t' 'NR>1{\$5=17}1'"
	# Wrong testing flag
	check_reuse_rejected wrong-testing "awk -F'\t' -v OFS='\t' 'NR>1{\$6=0}1'"
	# Wrong format
	check_reuse_rejected wrong-format "awk -F'\t' -v OFS='\t' 'NR>1{\$7=1}1'"
	# Wrong sanitizer (run with SANITIZE=1 against none provenance)
	check_reuse_rejected wrong-sanitizer "cat" SANITIZE=1
	# Wrong serialization (SQL batch parallel)
	check_reuse_rejected wrong-serial "sed 's/regress_jobs=1/regress_jobs=4/'"
	# Wrong grouping (SQL batch with extra test)
	check_reuse_rejected wrong-group "sed 's/compat\/f1\/mixed_dependency_lifecycle/compat\/f1\/mixed_dependency_lifecycle,extra\/test/'"
	# Wrong configuration (different PGOPTIONS)
	check_reuse_rejected wrong-config "cat" PGOPTIONS="-c work_mem=64MB"
	# Skipped status in provenance
	check_reuse_rejected skipped-status "sed 's/\tpass$/\tskip/'"
	# Duplicated record in provenance
	check_reuse_rejected dup-prov "awk '{print} END{print}'"
	# Reordered records in provenance
	check_reuse_rejected reordered-prov "awk 'NR==1{print;next} NR==2{a=\$0;next} NR==3{print;print a;next} {print}'"
	# Missing record in provenance
	check_reuse_rejected missing-prov "head -n 13"

	# 3d. Dirty worktree and new commit in fixture repo both invalidate prior clean provenance
	echo "# dirty" >>"$FX/test/scaling/Makefile"
	if ! run_fx "$T/run-dirty-rev" SIFT_LIFECYCLE_REUSE_DIR="$T/run1/lifecycle"; then
		fail "dirty-worktree fallback run failed: $(cat "$T/run-dirty-rev/run.log")"
	elif [[ $(wc -l <"$T/run-dirty-rev/calls.log") != 5 ]]; then
		fail "dirty worktree did not invalidate prior clean provenance (calls=$(wc -l <"$T/run-dirty-rev/calls.log"))"
	fi
	git -C "$FX" -c user.name='Test User' -c user.email='test@example.com' commit -qa -m 'fixture: bump'
	if ! run_fx "$T/run-new-rev" SIFT_LIFECYCLE_REUSE_DIR="$T/run1/lifecycle"; then
		fail "new-commit fallback run failed: $(cat "$T/run-new-rev/run.log")"
	elif [[ $(wc -l <"$T/run-new-rev/calls.log") != 5 ]]; then
		fail "new commit did not invalidate prior revision provenance (calls=$(wc -l <"$T/run-new-rev/calls.log"))"
	fi
fi

# 3e. Live harness negative controls: duplicated SQL, missing SQL, skipped TAP, missing isolation
if run_fx "$T/neg-sql-dup" STUB_SQL_MODE=dup; then
	fail "duplicated SQL ok line was accepted"
fi
if run_fx "$T/neg-sql-miss" STUB_SQL_MODE=missing; then
	fail "missing SQL ok line was accepted"
fi
if run_fx "$T/neg-tap-skip" STUB_TAP_MODE=skip; then
	fail "skipped TAP test was accepted"
fi
if run_fx "$T/neg-tap-zero" STUB_TAP_MODE=zero; then
	fail "1..0 TAP plan was accepted"
fi
if run_fx "$T/neg-iso-miss" STUB_ISO_MODE=missing; then
	fail "missing isolation ok line was accepted"
fi

# 4. CI plan integration, affected-plan independence, and fast-gate separation
plan18=$(env SIFT_CI_PG_MAJOR=18 SIFT_FORMAT=2 "$REPO/scripts/ci.sh" --plan quick) || fail "--plan quick PG18 F2 failed"
grep -q '^lifecycle lifecycle pool ' <<<"$plan18" || fail "PG18 F2 plan missing lifecycle pool job"

plan17=$(env SIFT_CI_PG_MAJOR=17 SIFT_FORMAT=2 "$REPO/scripts/ci.sh" --plan quick) || fail "--plan quick PG17 failed"
if grep -q '^lifecycle ' <<<"$plan17"; then
	fail "PG17 plan unexpectedly queued lifecycle"
fi

planf1=$(env SIFT_CI_PG_MAJOR=18 SIFT_FORMAT=1 "$REPO/scripts/ci.sh" --plan quick) || fail "--plan quick PG18 F1 failed"
if grep -q '^lifecycle ' <<<"$planf1"; then
	fail "PG18 F1 plan unexpectedly queued lifecycle"
fi

# Affected plan omitting component jobs must retain independent lifecycle job
plan_aff=$(env SIFT_CI_PG_MAJOR=18 SIFT_FORMAT=2 SIFT_CI_AFFECTED='^lifecycle$' "$REPO/scripts/ci.sh" --plan quick) ||
	fail "--plan quick with SIFT_CI_AFFECTED=^lifecycle$ failed"
grep -q '^lifecycle lifecycle pool ' <<<"$plan_aff" ||
	fail "affected plan omitting component jobs dropped lifecycle"

# Verify lifecycle_plan_reusable in scripts/ci/jobs.sh rejects normal batched/sliced CI plans
# and accepts only exact matching executed provenance.
if ! bash -c '
	set -euo pipefail
	REPO=$1; S=$REPO/scripts; PG_MAJOR=18; FORMAT=2; SHARD=1
	format1_skips() { return 1; }
	source "$S/ci/jobs.sh"
	# Normal CI jobs: batched SQL, sliced isolation, non-verbose TAP, scaling-ops --quick
	queue installcheck-batch1 installcheck 1 "$S/pgtest.sh" regress col/f2/derived_delta_locality extra/other
	queue isolation-1 isolation 1 "$S/run/isolation.sh" --slice 1/4
	queue tap-shell-maint/progress_live tap-shell 0 "$S/pgtest.sh" tap maint/progress_live
	queue scaling-c scaling-c 1 "$S/check/scaling-ops.sh" --quick
	! lifecycle_plan_reusable
	# Exact provenance match across all 4 groups
	J_ID=() J_SUITE=() J_CLUSTER=() J_CMD=()
	queue lc-sql installcheck 1 env SIFT_REGRESS_JOBS=1 "$S/pgtest.sh" regress col/f2/derived_delta_locality col/f2/compact_light_cycles compat/f1/mixed_planning_budget compat/f1/mixed_dependency_lifecycle
	queue lc-iso isolation 1 "$S/run/isolation.sh" col/f2/build_progress_live
	queue lc-tap tap-shell 0 env SIFT_TAP_JOBS=1 PROVE_FLAGS=--verbose "$S/pgtest.sh" tap col/f2/locate_manifest_churn maint/drop_index_yield maint/async_disable_running col/f2/scope_parallel_memory maint/progress_live col/f2/maintenance_fanout
	queue lc-scale scaling-c 1 bash -c "check_scaling_c cache_eviction && check_scaling_c --negative-test"
	lifecycle_plan_reusable
' _ "$REPO"; then
	fail "lifecycle_plan_reusable provenance contract failed"
fi

# Fast-gate lifecycle remains separate from scripts/run/lifecycle.sh
fg_dry=$("$REPO/scripts/fast-gate.sh" --dry-run) || fail "fast-gate.sh --dry-run failed"
grep -q ' lifecycle ' <<<"$fg_dry" || fail "fast-gate.sh --dry-run missing its own lifecycle step"
if grep -q 'scripts/run/lifecycle\.sh' <<<"$fg_dry"; then
	fail "fast-gate.sh must keep its DML/DDL lifecycle smoke separate from scripts/run/lifecycle.sh"
fi

(( bad )) || echo "lifecycle-results: ok"
exit "$bad"
