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

join_comma() {
	local IFS=,
	echo "$*"
}

hash_stdin() {
	scripts/build/sha256.sh | cut -c1-16
}

current_revision() {
	if [[ -n ${SIFT_LIFECYCLE_REVISION:-} ]]; then
		echo "$SIFT_LIFECYCLE_REVISION"
		return
	fi
	local head dirty dirty_hash
	head=$(git rev-parse HEAD 2>/dev/null || echo "nogit")
	dirty=$(git status --porcelain 2>/dev/null || true)
	if [[ -z $dirty ]]; then
		echo "${head}:clean"
	else
		dirty_hash=$({ printf '%s\n' "$dirty"; git diff HEAD 2>/dev/null || true; } | hash_stdin)
		echo "${head}:dirty:${dirty_hash}"
	fi
}

current_config() {
	local pgopts=${PGOPTIONS:-} root_kind=local
	pgopts=${pgopts//$'\t'/ }
	pgopts=${pgopts//$'\n'/ }
	[[ -z ${SIFT_PREBUILT_ROOT:-} ]] || root_kind=prebuilt
	printf 'pgoptions=%s;cassert=%s;quick=%s;pooled=%s;root=%s' \
		"$pgopts" "${SIFT_CI_ASSERT:-0}" "${SIFT_QUICK:-0}" "${SIFT_POOLED_CLUSTER:-0}" "$root_kind"
}

serialization_of() {
	case $1 in
		sql) echo 'regress_jobs=1' ;;
		isolation) echo 'iso_jobs=1;slice=1/1' ;;
		tap) echo 'tap_jobs=1;prove_verbose=1;pooled=0' ;;
		scaling) echo 'serial' ;;
	esac
}

grouping_of() {
	local kind=$1 id=$2
	case $kind in
		sql) join_comma "${sql[@]}" ;;
		isolation) join_comma "${isolation[@]}" ;;
		tap) join_comma "${tap[@]}" ;;
		scaling)
			if [[ $id == sensitivity ]]; then
				echo 'negative-test+incomplete-reject'
			else
				echo "$id"
			fi
			;;
	esac
}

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

expected_provenance() {
	local rev san cfg item kind id
	rev=$(current_revision)
	san=${SANITIZE:-none}
	cfg=$(current_config)
	printf 'kind\tid\tinvariant\trevision\tpg\ttesting\tformat\tsanitizer\tserialization\tgrouping\tconfiguration\tstatus\n'
	for item in "${LIFECYCLE_ITEMS[@]}"; do
		kind=${item%%:*}
		id=${item#*:}
		printf '%s\t%s\t%s\t%s\t18\t1\t2\t%s\t%s\t%s\t%s\tpass\n' \
			"$kind" "$id" "${id##*/}" "$rev" "$san" \
			"$(serialization_of "$kind")" "$(grouping_of "$kind" "$id")" "$cfg"
	done
}

verify() {
	[[ -f ${1:-} ]] && [[ $(wc -l <"$1") == "${#LIFECYCLE_ITEMS[@]}" ]] &&
		cmp -s "$1" <(records "${all_invariants[@]}")
}

verify_provenance() {
	[[ -f ${1:-} ]] && [[ $(wc -l <"$1") == "$(( ${#LIFECYCLE_ITEMS[@]} + 1 ))" ]] &&
		cmp -s "$1" <(expected_provenance)
}

# reuse_group_valid DIR KIND: succeeds only when DIR holds a structurally complete,
# ordered, non-duplicated, non-skipped evidence+provenance pair and every row for KIND
# matches current executed provenance identically.
reuse_group_valid() {
	local dir=$1 want_kind=$2 ev="$1/invariants.jsonl" prov="$1/provenance.tsv"
	[[ -n $dir && -f $ev && -f $prov ]] || return 1
	verify "$ev" || return 1
	[[ $(wc -l <"$prov") == "$(( ${#LIFECYCLE_ITEMS[@]} + 1 ))" ]] || return 1
	# Reject any structural corruption (reordered, duplicated, missing, or non-pass status) in the source provenance.
	cmp -s <(cut -f1-3,12 "$prov") <(expected_provenance | cut -f1-3,12) || return 1
	# Require byte-exact provenance match on every row of the requested kind.
	cmp -s <(awk -F'\t' -v k="$want_kind" 'NR == 1 || $1 == k' "$prov") \
		<(expected_provenance | awk -F'\t' -v k="$want_kind" 'NR == 1 || $1 == k')
}

case ${1:-} in
	--list) list_items; exit 0 ;;
	--verify)
		verify "${2:-}" || exit 1
		if [[ ${3:-} == --provenance ]]; then
			verify_provenance "${4:-}" || exit 1
		fi
		exit 0
		;;
esac

[[ $(pg_config --version) == "PostgreSQL 18."* && ${SIFT_TESTING-1} == 1 && ${SIFT_FORMAT:-2} == 2 ]]
out=${SIFT_TMP:?}/lifecycle
mkdir -p "$out"
evidence=${SIFT_LIFECYCLE_EVIDENCE:-$out/invariants.jsonl}
provenance=${SIFT_LIFECYCLE_PROVENANCE:-$out/provenance.tsv}
reuse_dir=${SIFT_LIFECYCLE_REUSE_DIR:-}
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

if [[ -n $reuse_dir ]] && reuse_group_valid "$reuse_dir" sql; then
	record "${sql[@]}"
else
	SIFT_REGRESS_JOBS=1 scripts/pgtest.sh regress "${sql[@]}" 2>&1 | tee "$out/sql.log"
	check_results "$out/sql.log" "${sql[@]}"
fi

if [[ -n $reuse_dir ]] && reuse_group_valid "$reuse_dir" isolation; then
	record "${isolation[@]}"
else
	scripts/run/isolation.sh "${isolation[@]}" 2>&1 | tee "$out/isolation.log"
	check_results "$out/isolation.log" "${isolation[@]}"
fi

if [[ -n $reuse_dir ]] && reuse_group_valid "$reuse_dir" tap; then
	record "${tap[@]}"
else
	SIFT_TAP_JOBS=1 PROVE_FLAGS=--verbose scripts/pgtest.sh tap "${tap[@]}" | tee "$out/tap.log"
	for name in "${tap[@]}"; do
		grep -Fq "test/t/$name.sh" "$out/tap.log"
	done
	if grep -Eiq '^1\.\.0|# *skip' "$out/tap.log"; then exit 1; fi
	record "${tap[@]}"
fi

if [[ -n $reuse_dir ]] && reuse_group_valid "$reuse_dir" scaling; then
	record cache_eviction
	if verify "$evidence"; then echo "incomplete evidence accepted" >&2; exit 1; fi
	record sensitivity
else
	nice make -s -j4 -C test/scaling OUT="$out/scaling" SAN="${SANITIZE:-}"
	"$out/scaling/check_scaling_c" cache_eviction
	record cache_eviction
	"$out/scaling/check_scaling_c" --negative-test
	if verify "$evidence"; then echo "incomplete evidence accepted" >&2; exit 1; fi
	record sensitivity
fi

verify "$evidence"
expected_provenance >"$provenance"
verify_provenance "$provenance"
