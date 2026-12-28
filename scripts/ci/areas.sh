#!/usr/bin/env bash
# Shared dependency-map owner: Bash ERE, exact known groups and captures 1..3.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
AREAS_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$AREAS_DIR/../lib/fragments.sh"
declare -A GROUP EXPAND_CACHE
ROWS=() FAST_ROWS=()
areas_load() {
	local k v
	GROUP=() EXPAND_CACHE=() ROWS=() FAST_ROWS=()
	while IFS=$'\t' read -r k v; do
		[[ -z $k || $k == '#'* ]] && continue
		if [[ $k == =* ]]; then GROUP[${k#=}]=$v
		elif [[ $v == fast:* ]]; then FAST_ROWS+=("$k"$'\t'"${v#fast:}")   # only the fast tier of a pull request reads these rows
		else ROWS+=("$k"$'\t'"$v"); fi
	done < <(frag_cat "$1")
}
areas_match() {
	local rc
	[[ $1 =~ $2 ]]; rc=$?
	if (( rc == 2 )); then echo "areas: invalid ERE: $2" >&2; exit 2; fi
	return "$rc"
}
# Expand using the snapshot of the path match, before any other ERE is tested.
# In owner mode, explicit owners are routed directly, leaving only residual jobs.
areas_expand() {
	local g n replacement raw=$1 cacheable=0
	if [[ ${AREA_OWNER_MODE:-0} == 0 && $raw != *\\[123]* ]]; then
		if [[ -n ${EXPAND_CACHE[$raw]+x} ]]; then
			AREA_JOBS=${EXPAND_CACHE[$raw]}
			return 0
		fi
		cacheable=1
	fi
	AREA_JOBS=$raw
	for g in "${!GROUP[@]}"; do
		replacement="(${GROUP[$g]})"
		if [[ ${AREA_OWNER_MODE:-} == 1 && " ${AREA_OWNERS[*]-} " == *" $g "* ]]; then replacement='(^$)'; fi
		AREA_JOBS=${AREA_JOBS//\{$g\}/$replacement}
	done
	for n in 1 2 3; do AREA_JOBS=${AREA_JOBS//\\$n/${AREA_CAPTURES[$n]-}}; done
	# Compile even when there are no candidate jobs.
	areas_match '' "$AREA_JOBS" || :
	(( cacheable )) && EXPAND_CACHE[$raw]=$AREA_JOBS
	return 0
}
areas_sql_consumers() {
	local root=${AREAS_ROOT:-${REPO:-$(cd "$AREAS_DIR/../.." && pwd)}}
	local f sql_in=() consumers
	[[ -d $root/test/sql && -f $AREAS_DIR/sql-inputs.py ]] || return 0
	for f in "$@"; do [[ $f == test/*.sql ]] && sql_in+=("$f"); done
	(( ${#sql_in[@]} )) || return 0
	if [[ -n ${AREAS_SQL_USE_MAP:-} && $root == "${AREAS_SQL_MAP_ROOT:-}" ]]; then
		consumers=$(for f in ${sql_in[@]+"${sql_in[@]}"}; do [[ -z ${AREAS_SQL_MAP[$f]:-} ]] || printf '%s\n' "${AREAS_SQL_MAP[$f]}"; done | LC_ALL=C sort -u)
	else
		consumers=$(python3 -I "$AREAS_DIR/sql-inputs.py" --root "$root" --consumers ${sql_in[@]+"${sql_in[@]}"}) || return 1
	fi
	[[ -z $consumers ]] || printf '^installcheck-(%s)$\n' "$(paste -sd'|' - <<<"$consumers")"
}
_areas_regex_into() {
	local f row hit out=() AREA_JOBS AREA_OWNER_MODE=0 sql_rx pat val files_nl
	local -A seen=()   # a diff of hundreds of files would repeat each row hundreds of times: the workflow output limit is 1 MB
	local -a AREA_CAPTURES=()
	if (( $# > 20 )); then
		files_nl=$(printf '%s\n' "$@")
		while IFS= read -r f; do
			[[ -n $f ]] || continue
			echo "areas: $f is in no row of scripts/ci/areas.tsv" >&2
			[[ -n ${seen[.]:-} ]] || { seen[.]=1; out+=(.); }
		done < <(areas_unmatched "$@")
		for row in ${ROWS[@]+"${ROWS[@]}"}; do
			[[ -n ${seen[.]:-} ]] && break
			pat=${row%%$'\t'*}
			val=${row#*$'\t'}
			[[ $val == - ]] && continue
			if [[ $val != *\\[123]* ]]; then
				areas_expand "$val"
				[[ -n ${seen[$AREA_JOBS]:-} ]] && continue
				if LC_ALL=C grep -Eq -- "$pat" <<<"$files_nl"; then
					seen[$AREA_JOBS]=1
					out+=("$AREA_JOBS")
				fi
			else
				while IFS= read -r f; do
					[[ -n $f ]] || continue
					areas_match "$f" "$pat" || continue
					AREA_CAPTURES=(${BASH_REMATCH[@]+"${BASH_REMATCH[@]}"})
					areas_expand "$val"
					[[ $AREA_JOBS == - || -n ${seen[$AREA_JOBS]:-} ]] || { seen[$AREA_JOBS]=1; out+=("$AREA_JOBS"); }
				done < <(LC_ALL=C grep -E -- "$pat" <<<"$files_nl" || :)
			fi
		done
	else
		for f in "$@"; do
			hit=
			for row in ${ROWS[@]+"${ROWS[@]}"}; do
				areas_match "$f" "${row%%$'\t'*}" || continue
				AREA_CAPTURES=(${BASH_REMATCH[@]+"${BASH_REMATCH[@]}"})
				hit=1
				areas_expand "${row#*$'\t'}"
				[[ $AREA_JOBS == - || -n ${seen[$AREA_JOBS]:-} ]] || { seen[$AREA_JOBS]=1; out+=("$AREA_JOBS"); }
			done
			[[ -n $hit ]] || { echo "areas: $f is in no row of scripts/ci/areas.tsv" >&2; seen[.]=1; out+=(.); }
		done
	fi
	if [[ -n ${seen[.]:-} ]]; then _AREA_OUT='^$|.'; return 0; fi
	sql_rx=$(areas_sql_consumers "$@") || return 1
	[[ -z $sql_rx || -n ${seen[$sql_rx]:-} ]] || { seen[$sql_rx]=1; out+=("$sql_rx"); }
	local IFS='|'
	_AREA_OUT="^\$${out[*]:+|${out[*]-}}"
}
areas_regex() { local _AREA_OUT; _areas_regex_into "$@" || return 1; printf '%s\n' "$_AREA_OUT"; }
# areas_unmatched FILE...: the files that no row matches, found with the paths of all rows as one ERE in one grep (areas_regex runs every row on every file, which a map of
# every tracked file makes 400,000 matches; a bash =~ per file took 19 s on the tree)
areas_unmatched() {
	local rx
	(( $# )) || return 0
	rx=$(printf '(%s)|' ${ROWS[@]+"${ROWS[@]%%$'\t'*}"}); rx=${rx%|}
	printf '%s\n' "$@" | LC_ALL=C grep -Ev -- "$rx" || :
}
# areas_invalid: a line for each row whose path or jobs (with the groups filled in and no captures) is not a valid ERE
areas_invalid() {
	local row AREA_JOBS out
	local -a AREA_CAPTURES=("" "" "" "")
	for row in ${ROWS[@]+"${ROWS[@]}"} ${FAST_ROWS[@]+"${FAST_ROWS[@]}"}; do
		out=$( ( areas_match '' "${row%%$'\t'*}" || :; areas_expand "${row#*$'\t'}" ) 2>&1 ) || echo "$out"
	done
}
# areas_fast_regex FILE...: areas_regex, except that a file a `fast:` row matches runs only the jobs of that row (the tests of its own area, not of the
# stack above it); the other files run what areas_regex gives them
_areas_fast_regex_into() {
	local f row hit out=() fast_sql=() rest_files=() AREA_JOBS AREA_OWNER_MODE=0 alt sql_rx fast_rx files_nl
	local -A seen=()   # the same: a branch of hundreds of files made 134 KB, past the 128 KB limit of one argument of the jq call that builds the matrix
	local -a AREA_CAPTURES=()
	if (( $# > 20 )) && (( ${#FAST_ROWS[@]} )); then
		files_nl=$(printf '%s\n' "$@")
		fast_rx=$(printf '(%s)|' ${FAST_ROWS[@]+"${FAST_ROWS[@]%%$'\t'*}"}); fast_rx=${fast_rx%|}
		while IFS= read -r f; do
			[[ -n $f ]] || continue
			for row in ${FAST_ROWS[@]+"${FAST_ROWS[@]}"}; do
				areas_match "$f" "${row%%$'\t'*}" || continue
				AREA_CAPTURES=(${BASH_REMATCH[@]+"${BASH_REMATCH[@]}"})
				areas_expand "${row#*$'\t'}"
				[[ -n ${seen[$AREA_JOBS]:-} ]] || { seen[$AREA_JOBS]=1; out+=("$AREA_JOBS"); }
				[[ $f != test/*.sql ]] || fast_sql+=("$f")
				break
			done
		done < <(LC_ALL=C grep -E -- "$fast_rx" <<<"$files_nl" || :)
		mapfile -t rest_files < <(LC_ALL=C grep -Ev -- "$fast_rx" <<<"$files_nl" || :)
		if (( ${#rest_files[@]} )); then
			_areas_regex_into ${rest_files[@]+"${rest_files[@]}"} || return 1
			alt=$_AREA_OUT
			if [[ $alt == . || $alt == '^$|.' ]]; then _AREA_OUT='^$|.'; return 0; fi
			[[ -n ${seen[$alt]:-} ]] || { seen[$alt]=1; out+=("$alt"); }
		fi
	else
		for f in "$@"; do
			hit=
			for row in ${FAST_ROWS[@]+"${FAST_ROWS[@]}"}; do
				areas_match "$f" "${row%%$'\t'*}" || continue
				AREA_CAPTURES=(${BASH_REMATCH[@]+"${BASH_REMATCH[@]}"})
				hit=1
				areas_expand "${row#*$'\t'}"
				[[ -n ${seen[$AREA_JOBS]:-} ]] || { seen[$AREA_JOBS]=1; out+=("$AREA_JOBS"); }
				[[ $f != test/*.sql ]] || fast_sql+=("$f")
				break
			done
			[[ -n $hit ]] && continue
			_areas_regex_into "$f" || return 1
			alt=$_AREA_OUT
			if [[ $alt == . || $alt == '^$|.' ]]; then _AREA_OUT='^$|.'; return 0; fi
			[[ -n ${seen[$alt]:-} ]] || { seen[$alt]=1; out+=("$alt"); }
		done
	fi
	if [[ -n ${seen[.]:-} ]]; then _AREA_OUT='^$|.'; return 0; fi
	if (( ${#fast_sql[@]} )); then
		sql_rx=$(areas_sql_consumers ${fast_sql[@]+"${fast_sql[@]}"}) || return 1
		[[ -z $sql_rx || -n ${seen[$sql_rx]:-} ]] || { seen[$sql_rx]=1; out+=("$sql_rx"); }
	fi
	local IFS='|'
	_AREA_OUT="^\$${out[*]:+|${out[*]-}}"
}
areas_fast_regex() { local _AREA_OUT; _areas_fast_regex_into "$@" || return 1; printf '%s\n' "$_AREA_OUT"; }
# One batch: jobs on NUL-delimited stdin, paths in argv, owner keys before --. The owners of each path are printed one a line, then a line `--`.
areas_owners() {
	local -a AREA_OWNERS=() AREA_CAPTURES JOBS=()
	local f row value g job hit live AREA_JOBS AREA_OWNER_MODE=1
	while [[ $1 != -- ]]; do AREA_OWNERS+=("$1"); shift; done
	shift
	mapfile -d '' -t JOBS
	for f in "$@"; do
		hit='' live=''
		for row in ${ROWS[@]+"${ROWS[@]}"}; do
			areas_match "$f" "${row%%$'\t'*}" || continue
			AREA_CAPTURES=(${BASH_REMATCH[@]+"${BASH_REMATCH[@]}"})
			hit=1 value=${row#*$'\t'}
			# `-`, {perf} (the perf harness and CI machinery) and {ci} (what only CI jobs can break) never change what a paired run times.
			[[ $value == - || $value == *'{perf}'* || $value == *'{ci}'* ]] && continue
			live=1
			if [[ $value == . ]]; then echo '*'; continue; fi
			for g in ${AREA_OWNERS[@]+"${AREA_OWNERS[@]}"}; do [[ $value == *"{$g}"* ]] && echo "$g"; done
			(( ${#JOBS[@]} )) || continue
			areas_expand "$value"
			for job in ${JOBS[@]+"${JOBS[@]}"}; do
				areas_match "$job" "$AREA_JOBS" || continue
				for g in ${AREA_OWNERS[@]+"${AREA_OWNERS[@]}"}; do areas_match "$job" "${GROUP[$g]}" && echo "$g"; done
			done
		done
		[[ -z $hit ]] && echo '*'
		[[ -n $hit && -z $live ]] && echo '-'
		echo --
	done
	return 0
}
areas_replay() {
	local path job phase selector failed=0 root=${AREAS_ROOT:-${REPO:-$(cd "$AREAS_DIR/../.." && pwd)}}
	local -a r_paths=() r_jobs=() r_phases=()
	local -A selections=()
	local need_sql=0 i
	while IFS=$'\t' read -r path job phase; do
		r_paths+=("$path") r_jobs+=("$job") r_phases+=("$phase")
		[[ $path == test/*.sql ]] && need_sql=1
	done
	local -A AREAS_SQL_MAP=()
	local AREAS_SQL_USE_MAP='' AREAS_SQL_MAP_ROOT=$root sql_edges inc stem
	if (( need_sql )) && [[ -d $root/test/sql && -f $AREAS_DIR/sql-inputs.py ]]; then
		sql_edges=$(python3 -I "$AREAS_DIR/sql-inputs.py" --root "$root" --edges) || return 1
		while IFS=$'\t' read -r inc stem; do
			[[ -n $inc ]] || continue
			AREAS_SQL_MAP[$inc]+="${AREAS_SQL_MAP[$inc]:+$'\n'}$stem"
		done <<<"$sql_edges"
		AREAS_SQL_USE_MAP=1
	fi
	for (( i = 0; i < ${#r_paths[@]}; i++ )); do
		path=${r_paths[i]} job=${r_jobs[i]} phase=${r_phases[i]}
		if [[ ! -f $path ]]; then
			echo "$phase: restore $path or update the phase declaration" >&2
			failed=1
			continue
		fi
		for selector in areas_regex areas_fast_regex; do
			if [[ -z ${selections[$selector:$path]:-} ]]; then
				if [[ $selector == areas_regex ]]; then
					_areas_regex_into "$path" || return
				else
					_areas_fast_regex_into "$path" || return
				fi
				selections[$selector:$path]=$_AREA_OUT
			fi
			if ! areas_match "$job" "${selections[$selector:$path]}"; then
				echo "$phase: $selector misses $job for $path: route the owner to its fixture in areas.tsv" >&2
				failed=1
			fi
		done
	done
	return "$failed"
}
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
	set -uo pipefail
	areas_load "$2"
	mode=$1; shift 2
	case $mode in
		--replay) areas_replay ;;
		--owners) areas_owners "$@" ;;
		--regex) areas_regex "$@" ;;
		*) echo 'areas: expected --owners, --replay or --regex' >&2; exit 2 ;;
	esac
fi
