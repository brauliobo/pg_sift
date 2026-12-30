# shellcheck shell=bash
# The summary of the run: one line per suite from the results file, the failures with the end of their logs, and the exit status.
# Sourced by scripts/ci.sh; not a script of its own.
# ---------- summary ----------
# SUITE: "status seconds skips where" of the jobs of one suite: FAIL when one failed or none ran, the time from the first start
# to the last end, the skip lines summed, the lane (or the number of lanes); then the failed jobs
summarize() {
	local expect=0 id
	for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ ${J_SUITE[$id]} == "$1" ]] && expect=$((expect + 1)); done
	awk -v s="$1" -v expect="$expect" '$2 == s { n++; sk += $5; if ($3 != "PASS") bad = bad " " $1
			if (!($6 in seen)) { seen[$6] = 1; nl++; lane = $6 }
			if (lo == "" || $7 < lo) lo = $7; if ($8 > hi) hi = $8 }
		END { printf "%s %d %d %s%s\n", (bad != "" || n == 0 || n < expect ? "FAIL" : "PASS"), hi - lo, sk, (nl > 1 ? nl "_lanes" : lane), bad }' "$LOG/results"
}
relative_paths() {
	local line
	while IFS= read -r line || [[ -n $line ]]; do
		line=${line//"$BASE/"/}
		printf '%s\n' "${line//"$REPO/"/}"
	done
}
limit_line_bytes() {
	local LC_ALL=C line end
	while IFS= read -r line || [[ -n $line ]]; do
		end=$1
		while (( end )) && [[ ${line:end:1} == [$'\x80'-$'\xbf'] ]]; do end=$((end - 1)); done
		printf '%s\n' "${line:0:end}"
	done
}
# The budget covers every named regression diff in the run, including headings and indentation.
named_diffs() {
	local f limit=${DIFF_LINES:-200}
	[[ $limit =~ ^(0|[1-9][0-9]?|1[0-9]{2})$ ]] || limit=200
	(( $# && limit )) || return 0
	sed -n 's/.*can be viewed in the file "\(.*regression\.diffs\)".*/\1/p' "$@" 2>/dev/null | LC_ALL=C sort -u |
		while IFS= read -r f; do [[ ! -s $f ]] || { printf '== %s\n' "${f#"$BASE"/}"; cat "$f"; }; done |
		head -n "$limit" | sed 's/^/    /' | limit_line_bytes 400
}
# not_run SUITE: the jobs of the suite that never started (a run over its cap starts no more), which is why a suite can be red with no failed job
not_run() { local id; for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ ${J_SUITE[$id]} == "$1" ]] && ! grep -q "^$id " "$LOG/results" && printf ' %s' "$id"; done; return 0; }
echo
green=$'\e[32m' red=$'\e[31m' off=$'\e[0m'
[[ -t 1 ]] || green= red= off=
failed=0
[[ -z ${PREP_FAILED:-} ]] || failed=1
failed_logs=()
[[ ! -e $LOG/cap_exceeded ]] || { failed=1; echo "$red$(cat "$LOG/cap_exceeded"): every server of the run was stopped, the jobs that were running failed on that and the others did not start$off"; }
# the suites in the order of the report (a suite not listed follows the others)
ORDER=(build simd-level)
(( ${#HARNESS[@]} == 0 )) || ORDER+=(${HARNESS[@]+"${HARNESS[@]}"})
for s in isa-baseline installcheck isolation-emulated isolation fuzz hardened static difftest-mutants soak soak-gin soak-col difftest difftest-nopos tap-shell tap ${SUITES[@]+"${SUITES[@]}"}; do
	[[ " ${SUITES[*]-} " != *" $s "* || " ${ORDER[*]-} " == *" $s "* ]] || ORDER+=("$s")
done
for s in ${ORDER[@]+"${ORDER[@]}"} leakcheck; do
	read -r status secs skips where bad <<<"$(summarize "$s")"
	line=$(printf '%s %-20s %5ss  %s skip lines  (%s)' "$status" "$s" "$secs" "$skips" "${where/_/ }")
	if [[ $status == PASS ]]; then echo "$green$line$off"; else failed=1; echo "$red$line$off"; fi
	# the log of a split suite: the logs of its jobs, in order
	[[ -f $LOG/$s.log ]] || for id in ${J_ID[@]+"${J_ID[@]}"}; do key=${id//\//__}; [[ ${J_SUITE[$id]} == "$s" && $id != "$s" && -f $LOG/$key.log ]] && { echo "== $id"; cat "$LOG/$key.log"; }; done >"$LOG/$s.log"
	[[ -z ${bad:-} ]] || echo "$red  failed:$bad$off"
	[[ $status == PASS ]] || { skipped=$(not_run "$s"); [[ -z $skipped ]] || echo "$red  not run:$skipped$off"; }
	# on a hosted runner the failed ids are an annotation of the job (readable through the API while the run goes) and a line of the step summary
	[[ -z ${bad:-} || -z ${GITHUB_ACTIONS:-} ]] || { echo "::error title=FAILED JOB::$s:$bad"; echo "- **$s** failed:$bad" >>"${GITHUB_STEP_SUMMARY:-/dev/null}"; }
	# Regression and TAP failures name the test or show why TAP stopped, with the first two lines of what a failed check read (check in test/t/lib/common.bash).
	for id in ${bad:-}; do
		key=${id//\//__}
		pat='^(not ok|FAILED--Further testing stopped)'
		if [[ $id == installcheck-* || $id == tap-* ]]; then
			awk -v pat="$pat" '$0 ~ pat { print; n = 0; next } /^# what the check read/ { n = 2 } n > 0 && /^# / { print; n--; next } { n = 0 }' "$LOG/$key.log" | head -30
		else tail -n 15 "$LOG/$key.log" 2>/dev/null; fi | relative_paths | limit_line_bytes 400 | sed "s/^/$red    /; s/\$/$off/"
		failed_logs+=("$LOG/$key.log")
	done
done
(( ${#failed_logs[@]} == 0 )) || named_diffs ${failed_logs[@]+"${failed_logs[@]}"}
# a server that crashed: the log of its job says only that psql lost the connection; the signal and the statement the backend ran are in the server log
if (( failed )); then
	find "$BASE" -path "$LOG" -prune -o -name '*.log' -print 2>/dev/null | xargs -r grep -hE -A1 'was terminated by signal|^TRAP:|PANIC:' 2>/dev/null | head -n 30 | relative_paths | limit_line_bytes 300 |
		{ read -r first && { echo "${red}server crashes (signal, statement, assertion):$off"; echo "$first"; cat; }; }
	# the full tier runs on the ASan build: a backend that ASan aborts (signal 6) has no stack in the server log, its report is in the sanitizer directory of the lane
	find "$BASE" -path "$LOG" -prune -o -path '*/sanitizer/*' -type f -print 2>/dev/null | head -n 5 | while read -r f; do
		echo "${red}sanitizer report ${f#"$BASE"/}:$off"; grep -m1 -A9 -E 'ERROR: |runtime error' "$f" | relative_paths | limit_line_bytes 240
	done
	# UBSan does not write to that directory: its runtime error and stack are in the server log (runs 40852955112: shards 18-3 and 18-7 had only these)
	find "$BASE" -path "$LOG" -prune -o -name postgres.log -print 2>/dev/null | head -n 20 | while read -r f; do
		grep -q 'runtime error' "$f" 2>/dev/null && { echo "${red}UBSan ${f#"$BASE"/}:$off"; grep -m1 -A9 'runtime error' "$f" | relative_paths | limit_line_bytes 240; }
	done
fi
# the sampler is reaped within 20 s whatever it does: a run must not outlive its summary (arm64 shard of run 40152868204)
if [[ -n ${STATS:-} ]]; then
	touch "$LOG/stats.stop"
	for _ in {1..20}; do kill -0 "$STATS" 2>/dev/null || break; sleep 1; done
	if kill -0 "$STATS" 2>/dev/null; then echo "ci: the footprint sampler did not end for 20 s:"; ps -o pid,stat,wchan:20,args --ppid "$STATS"; kill -9 "$STATS"; fi
	wait "$STATS" 2>/dev/null
	cat "$LOG/stats.txt"
fi
# the slope of every case of the memory gates, passed or not: the hosted logs of each major and architecture are where their spread is read (a case at its ceiling is a flake in waiting)
slopes=$(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ $id == tap-shell-mem/slope* ]] && slope_lines "$id" "$LOG/${id//\//__}.log"; done)
[[ -z $slopes ]] || { echo "memory slopes by case (job, B/row, peaks, ceiling):"; echo "$slopes"; }
# the disk and WAL bytes of every row of the storage gate, passed or open: the hosted logs of each major and architecture are where a case drifts toward its ceiling
bprs=$(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ $id == tap-shell-core/storage_bpr* ]] && bpr_lines "$id" "$LOG/${id//\//__}.log"; done)
[[ -z $bprs ]] || { echo "storage disk and WAL bytes per row by case (job, disk, wal, ratios, open debt):"; echo "$bprs"; }
# the counts of every case of the load gate, passed or open: the hosted logs of each major and architecture are where a share of waits or a p99 ratio drifts toward its ceiling
loads=$(for id in ${J_ID[@]+"${J_ID[@]}"}; do [[ $id == tap-shell-core/load_* ]] && load_lines "$id" "$LOG/${id//\//__}.log"; done)
[[ -z $loads ]] || { echo "load and contention counts by case (job, ledger, oracle, waits, ratios, open debt):"; echo "$loads"; }
# the skips, with their reasons (the logs of the jobs that passed are gone with the scratch directory; the retained summary has them), and the jobs that outgrew their estimate
echo "jobs by state, and the skips with their reasons:"
summary_report "$LOG/jobs.tsv" || failed=1
[[ ! -s $LOG/estimates ]] || { echo "scratch above the estimate of EST_MB (scripts/ci/jobs.sh): job, measured MB, estimate MB"; sed 's/^/  /' "$LOG/estimates"; }
logs=$LOG
[[ -z ${CI:-} ]] || logs=./${LOG#"$BASE"/}
echo "processors busy: $(processors_busy "$POOL_START" "$POOL_END") while the pool ran, $(processors_busy "$POOL_END" "$(processor_ticks)") after it"
printf 'wall %ss (%s lanes), peak scratch %s MB, logs %s\n' "$((SECONDS - t0))" "$LANES" "$(cat "$LOG/peak_mb" 2>/dev/null || echo '<2')" "$logs"
exit $failed
