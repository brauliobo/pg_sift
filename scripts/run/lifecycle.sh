#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
sql=(col/f2/derived_delta_locality col/f2/compact_light_cycles compat/f1/mixed_planning_budget compat/f1/mixed_dependency_lifecycle)
tap=(col/f2/locate_manifest_churn maint/drop_index_yield maint/async_disable_running col/f2/scope_parallel_memory
	maint/progress_live col/f2/maintenance_fanout)
records() {
	printf '{"pg":18,"invariant":"%s","status":"pass"}\n' "${@##*/}"
}
verify() {
	[[ $(wc -l <"$1") == 13 ]] && cmp -s "$1" <(records "${sql[@]}" build_progress_live "${tap[@]}" cache_eviction sensitivity)
}
if [[ ${1:-} == --verify ]]; then verify "$2"; exit; fi

[[ $(pg_config --version) == "PostgreSQL 18."* && ${SIFT_TESTING-1} == 1 && ${SIFT_FORMAT:-2} == 2 ]]
out=${SIFT_TMP:?}/lifecycle
mkdir -p "$out"
evidence=${SIFT_LIFECYCLE_EVIDENCE:-$out/invariants.jsonl}
: >"$evidence"
record() { records "$@" | tee -a "$evidence"; }

check_results() {
	local log=$1 name
	shift
	for name; do
		awk -v name="$name" '$1 == "ok" && $3 == "-" && $4 == name {n++} END {exit n != 1}' "$log"
		record "$name"
	done
}

SIFT_REGRESS_JOBS=1 scripts/pgtest.sh regress "${sql[@]}" 2>&1 | tee "$out/sql.log"
check_results "$out/sql.log" "${sql[@]}"
scripts/run/isolation.sh col/f2/build_progress_live 2>&1 | tee "$out/isolation.log"
check_results "$out/isolation.log" col/f2/build_progress_live
SIFT_TAP_JOBS=1 PROVE_FLAGS=--verbose scripts/pgtest.sh tap "${tap[@]}" | tee "$out/tap.log"
for name in "${tap[@]}"; do
	grep -Fq "test/t/$name.sh" "$out/tap.log"
done
if grep -Eiq '^1\.\.0|# *skip' "$out/tap.log"; then exit 1; fi
record "${tap[@]}"
nice make -s -j4 -C test/scaling OUT="$out/scaling" SAN="${SANITIZE:-}"
"$out/scaling/check_scaling_c" cache_eviction
record cache_eviction
"$out/scaling/check_scaling_c" --negative-test
if verify "$evidence"; then echo "incomplete evidence accepted" >&2; exit 1; fi
record sensitivity
verify "$evidence"
