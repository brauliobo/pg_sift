#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
cd "$(dirname "$0")/../.."

# Single ordered definition of the 13 required PG18 testing F2 lifecycle invariants.
LIFECYCLE_ITEMS=(
	sql:col/f2/derived_delta_locality
	sql:col/f2/compact_light_cycles
	sql:compat/f1/mixed_planning_budget
	sql:compat/f1/mixed_dependency_lifecycle
	isolation:col/f2/build_progress_live
	tap:col/f2/locate_manifest_churn
	tap:maint/drop_index_yield
	tap:maint/async_disable_running
	tap:col/f2/scope_parallel_memory
	tap:maint/progress_live
	tap:col/f2/maintenance_fanout
	scaling:cache_eviction
	scaling:sensitivity
)

sql=() isolation=() tap=() all_invariants=()
for item in "${LIFECYCLE_ITEMS[@]}"; do
	kind=${item%%:*}
	id=${item#*:}
	inv=${id##*/}
	all_invariants+=("$inv")
	case $kind in
		sql) sql+=("$id") ;;
		isolation) isolation+=("$id") ;;
		tap) tap+=("$id") ;;
	esac
done

list_items() {
	local item kind id
	for item in "${LIFECYCLE_ITEMS[@]}"; do
		kind=${item%%:*}
		id=${item#*:}
		printf '%s\t%s\t%s\n' "$kind" "$id" "${id##*/}"
	done
}

records() {
	printf '{"pg":18,"invariant":"%s","status":"pass"}\n' "${@##*/}"
}

verify() {
	[[ -f ${1:-} ]] && [[ $(wc -l <"$1") == "${#LIFECYCLE_ITEMS[@]}" ]] &&
		cmp -s "$1" <(records "${all_invariants[@]}")
}

case ${1:-} in
	--list) list_items; exit 0 ;;
	--verify) verify "${2:-}"; exit ;;
esac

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
scripts/run/isolation.sh "${isolation[@]}" 2>&1 | tee "$out/isolation.log"
check_results "$out/isolation.log" "${isolation[@]}"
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
