#!/usr/bin/env bash
# Footprint sampler of scripts/ci.sh (SIFT_CI_STATS=1): every five seconds, the disk blocks of the scratch directory by component and
# by lane, and the memory (PSS) of the postgres processes that run in it. Prints the peak of each, and the sample of the peak
# total, when logs/stats.stop exists or it gets TERM.
#
#   scripts/ci/stats.sh SCRATCH_DIR
#
# The jobs: the peak of the lane directory while a job ran in it (the lane runs one job at a time, so it is the job's, with the
# cluster of the lane under it).
#
# Components: pg_wal, base (table and index files), temp (pgsql_tmp), data (the rest of a data directory), logs, regress (output of
# pg_regress), work (fuzz, difftest, soak, isolation, sanitizer reports), install (the staged build, the initdb templates), tap
# (what else is in a job directory), other (listed by its three leading path levels at its peak).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
BASE=$1
STATS_SLEEP=${STATS_SLEEP:-5}
declare -A peak lane_peak job_peak lane_size
total_peak=0 rss_peak=0 at_peak= other_at_peak=

# shellcheck disable=SC2016  # awk program
classify='{
	b = $1 * 512; p = $2
	split(p, d, "/"); lane = d[1]
	if (p ~ /(^|\/)pg_wal\//) c = "pg_wal"
	else if (p ~ /pgsql_tmp/) c = "temp"
	else if (p ~ /(^|\/)base\//) c = "base"
	else if (p ~ /(^|\/)regress\//) c = "regress"
	else if (p ~ /(^|\/)(data|pgdata)\// ) c = "data"
	else if (p ~ /\.log$|\/log\//) c = "logs"
	else if (p ~ /(^|\/)(fuzz|difftest|soak|isolation|sanitizer)\//) c = "work"
	else if (p ~ /^(root|initdb-)/) c = "install"
	else if (p ~ /^logs\//) c = "logs"
	else if (p ~ /\/tap/) c = "tap"
	else c = "other"
	if (c == "other") { split(p, e, "/"); od[e[1] "/" e[2] "/" e[3]] += b }
	comp[c] += b; ln[lane] += b; tot += b
}
END { for (k in od) print "o", k, od[k]; for (c in comp) print "c", c, comp[c]; for (l in ln) print "l", l, ln[l]; print "t", "total", tot }'

pss_mb() { # postgres processes of this scratch directory
	local pidfile pid
	local -a children
	while IFS= read -r -d '' pidfile; do
		{ read -r pid <"$pidfile"; } 2>/dev/null || continue
		pid=${pid#-}
		[[ /proc/$pid/cwd -ef ${pidfile%/*} ]] || continue
		children=()
		{ read -ra children <"/proc/$pid/task/$pid/children"; } 2>/dev/null
		printf '/proc/%s/smaps_rollup\n' "$pid" ${children[@]+"${children[@]}"}
	done < <(find "$BASE" -type f -name postmaster.pid -print0 2>/dev/null) | awk '
		{ while ((getline line < $0) > 0) if (line ~ /^Pss:/) { split(line, f); kb += f[2]; break }
		  close($0) }
		END { printf "%d\n", kb / 1024 }'
}

running_jobs() { # claimed jobs without a result, in the lane that wrote its name in the claim
	local c id lane
	for c in "$BASE"/claims/*/lane; do
		[[ -f $c ]] || continue
		id=$(basename "$(dirname "$c")") lane=$(<"$c")
		grep -q "^$id " "$BASE/logs/results" 2>/dev/null && continue
		(( ${lane_size[$lane]:-0} > ${job_peak[$id]:-0} )) && job_peak[$id]=${lane_size[$lane]}
	done
}

report() {
	local k
	echo "scratch peak by component (MB, each at its own peak; the sum of the peaks is higher than the peak total):"
	for k in pg_wal base data temp logs regress work install tap other; do printf '  %-8s %6d\n' "$k" $(( ${peak[c $k]:-0} / 1048576 )); done
	echo "  peak total $((total_peak / 1048576)) MB at: ${at_peak}"
	echo "other at its peak (MB, three path levels):"
	printf '%s' "$other_at_peak" | sort -rn | head -8 | awk '{ printf "  %6d %s\n", $1 / 1048576, $2 }'
	echo "scratch peak by lane (MB):"
	for k in "${!lane_peak[@]}"; do printf '  %-14s %6d\n' "$k" $(( ${lane_peak[$k]} / 1048576 )); done | sort
	echo "scratch peak by job (MB, the lane directory while it ran):"
	for k in "${!job_peak[@]}"; do printf '  %-40s %6d\n' "$k" $(( ${job_peak[$k]} / 1048576 )); done | sort -k2 -n -r | head -"${JOBS_SHOWN:-12}"
	echo "postgres processes, peak PSS: $rss_peak MB"
}
# The run ends the sampler with the file logs/stats.stop, which the loop reads every five seconds; TERM and INT do the same. A signal handler given as a string failed to
# parse once on a hosted runner ("trap: line 2: unexpected EOF", the sampler then outlived the run by 20 s): a function has nothing to parse.
SLEEP_PID=
finish() { [[ -z $SLEEP_PID ]] || kill "$SLEEP_PID" 2>/dev/null; report; exit 0; }
trap finish TERM INT

while [[ ! -e $BASE/logs/stats.stop ]]; do
	sample=$(find "$BASE" -type f -printf '%b %P\n' 2>/dev/null | awk "$classify")
	line='' total=0 others='' new_other=0
	while read -r kind name bytes; do
		case $kind in
			c) [[ $name == other ]] && (( bytes > ${peak[c other]:-0} )) && new_other=1
			   (( bytes > ${peak[c $name]:-0} )) && peak[c $name]=$bytes; line+="$name=$((bytes / 1048576)) " ;;
			o) others+="$bytes $name"$'\n' ;;
			l) lane_size[$name]=$bytes; (( bytes > ${lane_peak[$name]:-0} )) && lane_peak[$name]=$bytes ;;
			t) total=$bytes ;;
		esac
	done <<<"$sample"
	(( new_other )) && other_at_peak=$others
	(( total > total_peak )) && { total_peak=$total; at_peak=$line; }
	running_jobs
	rss=$(pss_mb)
	(( rss > rss_peak )) && rss_peak=$rss
	sleep "$STATS_SLEEP" &
	SLEEP_PID=$!
	wait "$SLEEP_PID" 2>/dev/null || true
	SLEEP_PID=
done
finish
