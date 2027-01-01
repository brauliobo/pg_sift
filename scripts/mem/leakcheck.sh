#!/usr/bin/env bash
# Resource and memory leak gate shared by every suite. Nothing in a suite refers to it by test: the hooks sit on the
# primitives all of them use (pgtest.sh conf/start/stop, test/t/lib/common.bash nodes, scripts/run/tap.sh, scripts/ci.sh), so a new
# test is covered without editing it.
#
#   scripts/mem/leakcheck.sh scan PATH...        fail on leak diagnostics in the server logs and sanitizer reports under PATH
#                                            (files as given, directories searched for postgres.log, tap/log/*.log, sanitizer/*)
#   scripts/mem/leakcheck.sh cluster DATA        invariants of a running cluster: no session left holding locks or a transaction, no
#                                            prepared transaction, long-lived processes (postmaster, workers) not grown
#   scripts/mem/leakcheck.sh stopped DATA        after the shutdown: no temporary file left behind
#   scripts/mem/leakcheck.sh before UNIT LOG...  the start of a unit of work (a regress test, a node): marks where its server logs end
#   scripts/mem/leakcheck.sh after UNIT DATA DB  the end of the unit: waits for its backends to exit, scans what the logs gained since `before`, checks the
#                                            shared state the backends leave behind; names the leak and fails
#   scripts/mem/leakcheck.sh baseline DATA       records the memory of those processes (the start of the cluster)
#   scripts/mem/leakcheck.sh growth FILE         sustained memory growth in the samples of leak_watch
#   scripts/mem/leakcheck.sh conf | env DIR      postgresql.conf lines | exports that run a server under ASan/UBSan/LeakSanitizer
#   scripts/mem/leakcheck.sh expect COUNT REGEX  a test that crashes or leaks on purpose declares the findings it expects
#   scripts/mem/leakcheck.sh selftest            proves the gate fails on every kind of leak and passes on a clean log
#
# Sourced (. scripts/mem/leakcheck.sh), it defines the leak_* functions. Server side, PostgreSQL reports what a transaction or
# backend leaves behind (buffer pins, relcache, TupleDesc, snapshot, lock and file references, "you don't own a lock",
# assertion failures, crashes) as log lines, and an ASan/UBSan/LeakSanitizer build reports memory errors and malloc leaks
# when each server process exits (LeakSanitizer needs the clean exit of a fast shutdown, an immediate one reports nothing).
# SIFT_TESTING builds also log the sift memory contexts that outlive a backend (src/core/leak_test.c). Exit 1 on a finding.
# Every driver brackets its unit of work with the same pair, leak_before and leak_after (scripts/pgtest.sh regress: a test; test/t/lib/common.bash: a node; one cluster
# for the drivers that have no smaller unit), and a driver without the pair fails scripts/check/leak-hooks.sh.
# SIFT_MEMCENSUS=KB|on (pgtest.sh) makes the servers write SIFTMEM lines; SIFT_MEMCENSUS_DIR keeps them (leak_harvest) for scripts/mem/report.py.
#
# LEAK_PROC_MB (32): growth of a long-lived server process; LEAK_GROWTH_MB (8), LEAK_GROWTH_R2 (0.8): growth of a sampled
# backend over the post-warmup samples that fails the soak (both plus LEAK_QUARANTINE_MB on an ASan server).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
LEAK_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# leak_quarantine_mb: what an ASan server holds for the memory it freed (the quarantine, 256 MB of the bytes asked for by default) before it is a
# leak: a checkpointer that unlinks files all day grows by it, a few hundred kB for each checkpoint, then stays. Its redzones and chunk headers
# make it resident at about 1.2 times that (the walreceiver of the standby of store_replica, which moves several MB of WAL a second: 10 MB + 1.16 times
# the quarantine on runs of 15 to 60 s of churn, 47 MB at a quarantine of 32 MB and 290 to 325 MB at 256 MB, flat from then on), so the allowance is 1.5 times
leak_quarantine_mb() { echo "${LEAK_QUARANTINE_MB:-$([[ $(cat "${SIFT_ROOT:-/nonexistent}/.flavor" 2>/dev/null) == asan* ]] && echo 384 || echo 0)}"; }

# regex <TAB> a sample log line it must match: one row per kind of leak. The selftest feeds every sample to the scanner.
LEAK_RULES=(
	$'resource was not closed\tWARNING:  resource was not closed: relation "pg_class"'
	$'buffer refcount leak\tWARNING:  buffer refcount leak: [123] (rel=base/5/1259, blockNum=0, flags=0x93800000, refcount=1 1)'
	$'reference leak\tWARNING:  TupleDesc reference leak: TupleDesc 0x55d0 (1259,-1) still referenced'
	$'is not owned by resource owner\tERROR:  relcache reference 0x7f12 is not owned by resource owner TopTransaction'
	$'snapshot [^ ]* still active\tWARNING:  snapshot 0x55d0c8 still active'
	$'you don\'t own a lock\tWARNING:  you don\'t own a lock of type ExclusiveLock'
	$'lock [^ ]* still held\tWARNING:  lock ExclusiveLock still held at transaction end'
	$'temporary files? (leak|and directories not closed)\tWARNING:  1 temporary files and directories not closed at end-of-transaction'
	$'leaking still-referenced relcache entry\tWARNING:  leaking still-referenced relcache entry for "pg_class"'
	$'is still referenced \\(local\tERROR:  block 3 of base/5/16384 is still referenced (local 1)'
	$'leaked (hash_seq_search|parallel context|AIO handle)\tWARNING:  leaked hash_seq_search scan for hash table 0x55d0'
	$'TRAP:\tTRAP: failed Assert("x == 1"), File: "bm25/eval/eval.c", Line: 1, PID: 42'
	$'PANIC:\tPANIC:  could not locate a valid checkpoint record'
	$'terminated by (signal|exception)\tLOG:  server process (PID 42) was terminated by signal 11: Segmentation fault'
	$'ERROR: (Address|Leak)Sanitizer\t==42==ERROR: AddressSanitizer: heap-buffer-overflow on address 0x1'
	$'runtime error:\tsrc/sift_bitmap.c:10:5: runtime error: shift exponent 64 is too large'
	$'SUMMARY: (Address|Undefined|Leak)Sanitizer\tSUMMARY: LeakSanitizer: 1000 byte(s) leaked in 1 allocation(s).'
	$'leaked server state\tleaked server state: session 42 idle holds ExclusiveLock on t'
	$'leaked server state: shared table\tleaked server state: shared table sift_col_dict_5 is mapped by 1 backend(s) with no session left'
	$'dynamic shared memory leak\tWARNING:  dynamic shared memory leak: segment 1234 still referenced'
	$'sift leak: memory context\tLOG:  sift leak: memory context "sift scan" (8192 bytes) still allocated in "TopMemoryContext" at backend exit'
)

leak_regex() { printf '%s\n' ${LEAK_RULES[@]+"${LEAK_RULES[@]}"} | cut -f1 | paste -sd'|' -; }

# postgresql.conf lines every test server gets (through pgtest.sh conf): the leak warnings are WARNING level and carry the pid
leak_conf() {
	echo "log_min_messages = warning"
	echo "log_line_prefix = '%m [%p] '"
}

# leak_sanitizer_env DIR: runs the servers started from this shell under the sanitizers; reports go to DIR/asan.<pid>.
# LeakSanitizer reports at every process exit and must not turn it into a crash (the postmaster restarts all
# on an unexpected exit code), so exitcode=0; scripts/mem/lsan.supp lists PostgreSQL's own startup allocations.
leak_sanitizer_env() {
	mkdir -p "$1"
	export LD_PRELOAD=$(gcc -print-file-name=libasan.so):$(gcc -print-file-name=libubsan.so)
	export ASAN_OPTIONS=detect_leaks=1:exitcode=0:abort_on_error=1:handle_abort=1:log_path=$1/asan
	export LSAN_OPTIONS=suppressions=$LEAK_DIR/lsan.supp:print_suppressions=0
	export UBSAN_OPTIONS=print_stacktrace=1:halt_on_error=1:log_path=$1/ubsan
}

# ---------- log scanning ----------

# leak_logs PATH...: the files to scan, files as given and directories searched for server logs and sanitizer reports
leak_logs() {
	local p
	for p in "$@"; do
		if [[ -f $p ]]; then echo "$p"
		else find "$p" -type f \( -name postgres.log -o -path '*/tap/log/*.log' -o -name 'asan.*' -o -name 'ubsan.*' -o -name leakcheck.findings \) 2>/dev/null; fi
	done
}

# leak_expect COUNT REGEX: the test about to run crashes or leaks COUNT times on purpose; scans find the file by name
leak_expect() { printf '%s\t%s\n' "$1" "$2" >>"${SIFT_TMP:-/tmp/sift-arch}/leakcheck.expect"; }

# leak_harvest FILE...: with SIFT_MEMCENSUS_DIR set, keeps the SIFTMEM lines of the server logs (src/core/memcensus.c) in that directory, one file for each
# log (named by SIFT_MEMCENSUS_LABEL and a checksum of its first line, so that a second scan of the same log replaces the first), for scripts/mem/report.py
leak_harvest() {
	[[ -n ${SIFT_MEMCENSUS_DIR:-} ]] || return 0
	local f tmp key
	mkdir -p "$SIFT_MEMCENSUS_DIR"
	tmp=$(mktemp "$SIFT_MEMCENSUS_DIR/.harvest.XXXXXX")
	for f in "$@"; do
		grep -a 'SIFTMEM ' "$f" >"$tmp" 2>/dev/null || continue
		key=$(head -1 "$tmp" | cksum | cut -d' ' -f1)
		cp "$tmp" "$SIFT_MEMCENSUS_DIR/${SIFT_MEMCENSUS_LABEL:-run}.$key.siftmem"
	done
	rm -f "$tmp"
}

# leak_scan PATH...: prints the findings, minus the expected ones, and fails if any remain
leak_scan() {
	local files found
	mapfile -t files < <(leak_logs "$@")
	(( ${#files[@]} )) || return 0
	leak_harvest ${files[@]+"${files[@]}"}
	found=$({ grep -aHnE -e "$(leak_regex)" ${files[@]+"${files[@]}"} 2>/dev/null || [[ $? -eq 1 ]]; } | leak_unexpected "$@")
	[[ -z $found ]] && return 0
	echo "leakcheck: $(wc -l <<<"$found") finding(s):" >&2
	head -30 <<<"$found" | cut -c1-300 >&2
	return 1
}

# stdin: file:line:text findings; drops the ones the expectation files under PATH... still allow. The expectations are the
# first awk input, after a line no finding can use up, so that having none does not read the findings as expectations.
leak_unexpected() {
	awk -F'\t' 'FNR == NR { n = FNR; cnt[n] = $1; re[n] = $2; next }
		{ for (i = 1; i <= n; i++) if (cnt[i] > 0 && $0 ~ re[i]) { cnt[i]--; next } print }' \
		<(echo -e '0\tnothing'; for p in "$@"; do [[ -d $p ]] && find "$p" -name leakcheck.expect -exec cat {} +; done 2>/dev/null) -
}

# ---------- cluster invariants ----------

leak_psql() { psql -X -qAt -v ON_ERROR_STOP=1 -d postgres "$@"; }

# leak_procs DATA: "pid starttime kB command" of the processes that live as long as the cluster: the postmaster and its
# auxiliary processes, found by their process titles
leak_procs() {
	local pid cmd start kb
	[[ -d /proc/self ]] || return 0   # no /proc (macOS): the growth check of the long-lived processes is skipped; the log scans and the cluster checks stay
	for pid in $(head -1 "$1/postmaster.pid") $(pgrep -P "$(head -1 "$1/postmaster.pid")"); do
		cmd=$(tr '\0' ' ' 2>/dev/null <"/proc/$pid/cmdline") || continue
		[[ $pid == $(head -1 "$1/postmaster.pid") || $cmd =~ ^postgres:\ (checkpointer|background\ writer|walwriter|autovacuum\ launcher|logical\ replication\ launcher|startup|walreceiver|archiver|io\ worker) ]] ||
			continue
		start=$(cut -d' ' -f22 "/proc/$pid/stat" 2>/dev/null) && kb=$(leak_anon_kb "$pid") || continue
		echo "$pid $start $kb ${cmd:0:40}"
	done
}

# Private anonymous memory of a process in kB: palloc and malloc, not the shared buffers
leak_anon_kb() { awk '/^Anonymous:/ { print $2 }' "/proc/$1/smaps_rollup" 2>/dev/null; }

leak_baseline() { leak_procs "$1" >"$1/leakcheck.baseline"; }

# leak_finding TEXT...: a finding of the cluster checks, kept in $SIFT_TMP for the scans of the whole run
leak_finding() { echo "leaked server state: $*" | tee -a "${SIFT_TMP:-/tmp/sift-arch}/leakcheck.findings" >&2; }

# an idle session that holds locks: a leak, unless it is a backend that has just disconnected and is still dropping its temporary tables
LEAK_IDLE_LOCKS="SELECT format('session %s %s holds %s on %s', a.pid, a.state, l.mode, coalesce(l.relation::regclass::text, l.locktype))
	FROM pg_stat_activity a JOIN pg_locks l USING (pid)
	WHERE a.backend_type = 'client backend' AND a.pid <> pg_backend_pid() AND l.granted
		AND l.locktype NOT IN ('virtualxid', 'transactionid') AND a.state = 'idle'"

# The shared tables of the test library (col/dsmreg.c) count the backends that map them: the probe asks for mappings held by other backends. A backend gives
# its count back when it detaches its segments, after it left pg_stat_activity, so the read repeats while any is above 0. Needs the test library
# (pg_sift_test): a cluster without the extension (a released library, whose build still ships the helper extension; a stock node that never loads pg_sift) has no counts to read.
# A primary reads them through a temporary function of the session over the C function of the library (no database or extension to create and drop); a standby cannot
# create one: it reads them in postgres when the extension replicated there, and has none to read without it.
# The maintenance launcher of a preloaded server (a child of the postmaster in DATA) maps the tables of its scheduler for as long as it lives: that is its mapping, not a session's
# A maintenance worker maps the tables of its work while it naps between runs: the check ends the workers first, and their exit gives back what they mapped
LEAK_LAUNCHER_TABLES='{sift_maint,sift_workers_2,sift_pacer_2,sift_shm_admit_1}'
LEAK_DSM_FN="CREATE FUNCTION pg_temp.leak_dsm_entries(others_only bool DEFAULT true, OUT name text, OUT build text, OUT size int8, OUT handle int8, OUT users int4) RETURNS SETOF record
	AS 'pg_sift', 'sift_test_dsm_entries' LANGUAGE C"
# leak_children DATA: the process titles of the children of the postmaster of DATA, one a line (read from /proc: pgrep scans every process of the host)
leak_children() {
	local pm kids=() c t
	read -r pm <"$1/postmaster.pid"
	[[ -r /proc/$pm/task/$pm/children ]] || { ps -o args= -p "$(pgrep -P "$pm" | paste -sd, -)" 2>/dev/null; return 0; }
	{ read -r -a kids; } 2>/dev/null <"/proc/$pm/task/$pm/children" || [[ ${#kids[@]} -gt 0 ]] || return 0
	for c in ${kids[@]+"${kids[@]}"}; do
		{ IFS= read -r -d '' t; } 2>/dev/null <"/proc/$c/cmdline" || continue
		echo "$t"
	done
}
leak_mapping_owners() {
	awk '/sift maintenance launcher/ { launchers++ }
		/^postgres: ([^:]+: )?sift gpu worker *$/ { gpu=1 }
		END { print launchers+0, gpu+0 }'
}
leak_shared_tables() {
	local out mode launchers gpu fn=sift._test_dsm_entries make=()
	[[ -n ${SIFT_TESTING-1} ]] || return 0
	for _ in $(seq 100); do   # a session that is only leaving (the last of a test) ends with its exit callbacks: busy while one is left, for up to 5 s
		mode=$(leak_psql -c "SELECT CASE WHEN NOT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_sift_test') THEN 'none'
			WHEN EXISTS (SELECT 1 FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()) THEN 'busy'
			WHEN NOT pg_is_in_recovery() THEN 'primary' WHEN EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'pg_sift_test') THEN 'standby' ELSE 'none' END")
		[[ $mode == busy ]] || break
		sleep 0.05
	done
	[[ $mode != none && $mode != busy ]] || return 0
	[[ $mode != primary ]] || make=(-c "$LEAK_DSM_FN") fn=pg_temp.leak_dsm_entries
	leak_psql -c "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE backend_type = 'sift maintenance'" >/dev/null
	for _ in $(seq 100); do
		read -r launchers gpu < <(leak_children "$1" | leak_mapping_owners)
		out=$(leak_psql ${make[@]+"${make[@]}"} -c "SELECT format('shared table %s is mapped by %s backend(s) with no session left', name, users)
			FROM $fn(true) WHERE users > CASE WHEN name = ANY ('$LEAK_LAUNCHER_TABLES') THEN $launchers
				WHEN name = 'sift_gpu_shm' THEN $gpu ELSE 0 END")
		[[ -n $out ]] || break
		sleep 0.05
	done
	[[ -z $out ]] || echo "$out"
}

# leak_cluster DATA: run against the cluster in DATA before it stops (PGHOST/PGPORT/PGUSER select it)
leak_cluster() {
	local data=$1 bad=0 line pid start kb name now max=$(( ${LEAK_PROC_MB:-32} + $(leak_quarantine_mb) ))
	for _ in $(seq 300); do [[ -n $(leak_psql -c "$LEAK_IDLE_LOCKS" 2>/dev/null) ]] || break; sleep 0.1; done   # a session that is only leaving ends with its exit callbacks
	while read -r line; do leak_finding "$line"; bad=1; done < <(leak_psql <<-SQL 2>&1 || echo "cannot query the cluster"
		$LEAK_IDLE_LOCKS;
		SELECT format('session %s is %s since %s', pid, state, xact_start) FROM pg_stat_activity
		WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND state LIKE 'idle in transaction%';
		SELECT 'prepared transaction ' || gid FROM pg_prepared_xacts;
	SQL
	)
	while read -r line; do [[ -z $line ]] || { leak_finding "$line"; bad=1; }; done < <(leak_shared_tables "$data")
	while read -r pid start kb name; do
		[[ -r /proc/$pid/stat && $(cut -d' ' -f22 "/proc/$pid/stat") == "$start" ]] || continue
		now=$(leak_anon_kb "$pid")
		(( now - kb <= max * 1024 )) || { leak_finding "$name (pid $pid) grew $(( (now - kb) / 1024 )) MB since the start"; bad=1; }
	done <"$data/leakcheck.baseline" 2>/dev/null
	return $bad
}

# leak_after_stop DATA: a clean shutdown ends every backend, and each one removes its temporary files (the chunks of the cache of the object store tier are kept for the next start by design)
leak_after_stop() {
	local f bad=0
	for f in $(find "$1" -path '*/pgsql_tmp/*' -type f ! -path '*/pgsql_tmp/pgsql_tmp_sift_tier.*/*.chk' 2>/dev/null); do leak_finding "temporary file left after shutdown: $f"; bad=1; done
	return $bad
}

# ---------- units of work: the before and after hooks ----------

LEAK_MARKS=${SIFT_TMP:-/tmp/sift-arch}/leakmarks

# leak_before UNIT LOG...: a unit of work starts; the sizes of its server logs are what leak_after reads from
leak_before() {
	local unit=$1 f
	shift
	mkdir -p "$LEAK_MARKS"
	for f in "$@"; do echo "$f $(wc -c <"$f" 2>/dev/null || echo 0)"; done >"$LEAK_MARKS/$unit"
	: >"$LEAK_MARKS/$unit.start"
}

# leak_wait_backends DATA DB: until no client backend of DB is left in the cluster. A backend leaves the process table after its exit
# callbacks, the sift leak report among them, and not before: pg_stat_activity forgets it earlier
leak_wait_backends() {
	for _ in $(seq 600); do
		leak_children "$1" | grep "^postgres: [^ ]* $2 " >/dev/null || return 0
		sleep 0.05
	done
	leak_finding "a backend of database $2 still runs after 30 s"
	return 1
}

# leak_after UNIT DATA DB: the unit is done, DB is the database it used. Fails with the leaked context, resource or table
leak_after() {
	local unit=$1 data=$2 db=$3 log off size rc=0
	leak_wait_backends "$data" "$db" || rc=1
	while read -r log off; do
		size=$(wc -c <"$log")
		(( size > off )) || continue
		tail -c +"$((off + 1))" "$log" >"$LEAK_MARKS/$unit.slice"
		leak_scan "$LEAK_MARKS/$unit.slice" 2>"$LEAK_MARKS/$unit.found" || { rc=1; sed "s|^|leak in $unit: |" "$LEAK_MARKS/$unit.found" >&2; }
	done <"$LEAK_MARKS/$unit"
	# sanitizer reports the unit's processes wrote: one file for each process, in the directory of the cluster
	while read -r log; do
		leak_scan "$log" 2>"$LEAK_MARKS/$unit.found" || { rc=1; sed "s|^|leak in $unit: |" "$LEAK_MARKS/$unit.found" >&2; }
	done < <(find "$(dirname "$data")" -maxdepth 2 -type f \( -name 'asan.*' -o -name 'ubsan.*' \) -newer "$LEAK_MARKS/$unit.start" 2>/dev/null)
	(( rc == 0 )) || echo "leakcheck: $unit leaves memory or resources behind: fix the allocation or the release that is wrong, do not allow-list the finding" >&2
	rm -f "$LEAK_MARKS/$unit" "$LEAK_MARKS/$unit.start" "$LEAK_MARKS/$unit.slice" "$LEAK_MARKS/$unit.found"
	return $rc
}

# leak_end DATA DIR STOP...: a cluster is done (STOP stops it fast, so that LeakSanitizer reports): invariants while it runs, the shutdown, what the shutdown leaves,
# the scan of every log under DIR
leak_end() {
	local data=$1 dir=$2 rc=0
	shift 2
	leak_cluster "$data" || rc=1
	"$@" || rc=1
	leak_after_stop "$data" || rc=1
	leak_scan "$dir" || rc=1
	return $rc
}

# ---------- memory growth ----------

# leak_sample: reads one PID per line and prints "epoch pid kB" per process
leak_sample() {
	local LC_ALL=C pid
	while IFS= read -r pid; do echo "$EPOCHREALTIME $pid $(leak_anon_kb "$pid")"; done
}

# leak_watch_start FILE PIDS_CMD [SECONDS]: samples the processes PIDS_CMD prints every SECONDS (2) in the background
leak_watch_start() {
	( while :; do leak_sample < <("$2"); sleep "${3:-2}"; done ) &
	LEAK_WATCH=$!
} >>"$1"

# leak_watch_stop FILE: stops the sampler and reports sustained growth
leak_watch_stop() {
	kill "$LEAK_WATCH" 2>/dev/null
	wait "$LEAK_WATCH" 2>/dev/null
	leak_growth "$1"
}

# leak_growth FILE: per process, least squares over the samples after the first third (the warmup of caches): a process
# that grows by LEAK_GROWTH_MB or more over that window along a straight line (R2 >= LEAK_GROWTH_R2) is leaking. An ASan
# server first fills its quarantine of freed memory (LEAK_QUARANTINE_MB, 384 resident), which is no leak either.
leak_growth() {
	local -x LC_ALL=C
	local slack
	slack=$(leak_quarantine_mb)
	sort -k2,2n -k1,1n "$1" | awk -v mb="$(( ${LEAK_GROWTH_MB:-8} + slack ))" -v r2min="${LEAK_GROWTH_R2:-0.8}" '
		{ n[$2]++; t[$2, n[$2]] = $1; v[$2, n[$2]] = $3 }
		END {
			for (p in n) {
				from = int(n[p] / 3) + 1; m = n[p] - from + 1
				if (m < 5) continue
				sx = sy = sxx = sxy = syy = 0
				for (i = from; i <= n[p]; i++) { x = t[p, i] - t[p, from]; y = v[p, i]; sx += x; sy += y; sxx += x * x; sxy += x * y; syy += y * y }
				den = m * sxx - sx * sx; vy = m * syy - sy * sy
				slope = den ? (m * sxy - sx * sy) / den : 0
				r2 = (den && vy) ? (m * sxy - sx * sy) ^ 2 / (den * vy) : 0
				grow = slope * (t[p, n[p]] - t[p, from]) / 1024
				verdict = (grow >= mb && r2 >= r2min) ? "GROWING" : "ok"
				printf "pid %s: %d samples, %.1f -> %.1f MB, %+.2f MB over %.2f s (R2 %.2f) %s\n", p, n[p], v[p, from] / 1024, v[p, n[p]] / 1024, grow, t[p, n[p]] - t[p, from], r2, verdict
				if (verdict == "GROWING") bad = 1
			}
			exit bad
		}'
}

# ---------- gate self test ----------

# leak_scan in a shell of its own with set -e: the one that a `||` of the caller would switch off
leak_scan_strict() { bash -c 'set -euo pipefail; source "$1"; leak_scan "$2"' _ "${BASH_SOURCE[0]}" "$1" 2>/dev/null; }

leak_test_watch_pids() { if [[ -f $d/watch ]]; then echo ready; else echo missing; fi >"$d/watch-ready"; }

leak_selftest() {
	local d dirty rc=0 rule re sample ready
	[[ $(leak_mapping_owners <<<"postgres: client sift gpu worker") == "0 0" ]] || return 1
	[[ $(printf '%s\n' 'postgres: sift maintenance launcher' 'postgres: sift gpu worker ' | leak_mapping_owners) == "1 1" ]] || return 1
	d=$(mktemp -d); trap "rm -rf '$d'; trap - RETURN" RETURN
	printf '%s\n' '2026-10-16 12:00:00.000 UTC [1] LOG:  database system is ready to accept connections' \
		'2026-10-16 12:00:01.000 UTC [1] LOG:  background worker "logical replication launcher" (PID 7) exited with exit code 1' \
		'2026-10-16 12:00:02.000 UTC [9] ERROR:  duplicate key value violates unique constraint "t_pkey"' >"$d/postgres.log"
	leak_scan "$d" 2>/dev/null || { echo "not ok: clean log rejected"; rc=1; }
	# under set -e, as scripts/pgtest.sh sanitizer-report runs it: no finding is exit 0, a finding is exit 1
	leak_scan_strict "$d" || { echo "not ok: clean log fails under set -e"; rc=1; }
	dirty=$(mktemp -d) && printf '%s\n' 'LOG:  server process (PID 42) was terminated by signal 6: Aborted' >"$dirty/postgres.log"
	leak_scan_strict "$dirty" && { echo "not ok: dirty log accepted under set -e"; rc=1; }
	rm -rf "$dirty"
	for rule in ${LEAK_RULES[@]+"${LEAK_RULES[@]}"}; do
		re=${rule%%$'\t'*} sample=${rule#*$'\t'}
		printf '%s\n' "$sample" >"$d/postgres.log"
		if leak_scan "$d" 2>/dev/null; then echo "not ok: missed '$re': $sample"; rc=1; fi
		if ! grep -qE -e "$re" <<<"$sample"; then echo "not ok: sample does not match '$re'"; rc=1; fi
	done
	sample='LOG:  server process (PID 42) was terminated by signal 6: Aborted'
	printf '%s\n' "$sample" "$sample" >"$d/postgres.log"
	SIFT_TMP=$d leak_expect 1 'terminated by signal 6'
	leak_scan "$d" 2>/dev/null && { echo "not ok: second hit allowed by one expectation"; rc=1; }
	SIFT_TMP=$d leak_expect 1 'terminated by signal 6'
	leak_scan "$d" 2>/dev/null || { echo "not ok: expected findings rejected"; rc=1; }
	# a scan root below a directory called sanitizer: the files of the root are not all sanitizer reports
	mkdir -p "$d/sanitizer/run" && printf '%s\n' "$sample" >"$d/sanitizer/run/postgres.log" && printf '1\tterminated by signal 6\n' >"$d/sanitizer/run/leakcheck.expect"
	leak_scan "$d/sanitizer/run" 2>/dev/null || { echo "not ok: a scan root below a sanitizer directory reads its expectations as findings"; rc=1; }
	awk 'BEGIN { for (i = 0; i < 30; i++) print i * 2, 7, 100000 + i * 6000; for (i = 0; i < 30; i++) print i * 2, 8, 100000 + (i % 3) * 50 }' >"$d/mem"
	LEAK_QUARANTINE_MB=0 leak_growth "$d/mem" >"$d/growth" && { echo "not ok: steady growth accepted"; rc=1; }
	grep -q 'pid 7: .*GROWING' "$d/growth" && grep -q 'pid 8: .*ok' "$d/growth" || { echo "not ok: growth verdict per process"; rc=1; }
	LC_ALL=C awk 'BEGIN {
		n = split("4 5 6 7 8 14 15 16 17 22 23 28 29 30 31 32 33 34 35 36 37 38 39 40", t)
		for (i = 1; i <= n; i++) { printf "%.1f 7 %d\n", t[i] / 10, 1500 * t[i]; printf "%.1f 8 2000\n", t[i] / 10 }
	}' >"$d/mem"
	LEAK_QUARANTINE_MB=0 leak_growth "$d/mem" >"$d/growth" && { echo "not ok: steady growth with uneven sampling accepted"; rc=1; }
	mkfifo "$d/watch-ready" || return 1
	leak_watch_start "$d/watch" leak_test_watch_pids || return 1
	{ read -r ready; leak_watch_stop "$d/watch" >/dev/null; } <"$d/watch-ready"
	[[ $ready == ready ]] || { echo "not ok: sample file missing when the PID lookup started"; rc=1; }
	rm -rf "$d"
	(( rc )) || echo "ok: ${#LEAK_RULES[@]} leak rules, expectations and growth fit behave"
	return $rc
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
	set -uo pipefail
	cmd=${1:-}
	shift || true
	case $cmd in
		scan) leak_scan "$@" ;;
		cluster) leak_cluster "$@" ;;
		stopped) leak_after_stop "$@" ;;
		before) leak_before "$@" ;;
		after) leak_after "$@" ;;
		baseline) leak_baseline "$@" ;;
		growth) leak_growth "$@" ;;
		conf) leak_conf ;;
		env) leak_sanitizer_env "$1" && env | grep -E '^(LD_PRELOAD|ASAN_OPTIONS|LSAN_OPTIONS|UBSAN_OPTIONS)=' | sed 's/^/export /' ;;
		expect) leak_expect "$@" ;;
		selftest) leak_selftest ;;
		*) sed -n '2,21p' "$0"; exit 1 ;;
	esac
fi
