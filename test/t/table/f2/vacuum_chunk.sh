#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The maintenance of a sift_table holds a memory that follows its budget and not its size (Spec 95, WS-95-1b). Every case is built at 1x, 2x and 4x of 16384 rows (8 to 10 times
# compressible payloads, parts written under a 64 MB maintenance_work_mem) and measured in a backend of its own at a 512 kB budget under temp_file_limit = 1MB:
#   alpha_mem  = peak(4x) / peak(1x), the peaks above a floor of the budget; at most 1.20            beta_exact = the slope of the bytes the memory scopes counted; at most 2 B/row
#   beta_rss   = the slope of the anonymous memory of the backend; at most 8 B/row                    temp_bytes = pg_stat_database.temp_bytes the case wrote; none
#   alpha_disk = the table after the case over the table before it; at most 2 (the parts that a VACUUM writes are beside the ones they replace)     alpha_time = cpu(4x) / cpu(1x), the backend's time on a CPU; at most 5.5
# vacuum_dead / vacuum_freeze: VACUUM and VACUUM FREEZE settle a partition of parts that each hold more than the budget in chunks of the budget (PROD-95-01); freeze_cap: sift.vacuum_rewrite_limit
# never stops a pass of VACUUM FREEZE: one pass freezes every part, the oldest transaction first, and pg_class.relfrozenxid follows; vm_span: the pass of the visibility map reads the addresses of a part that spans a
# map page for each of the pages and not the columns (R1-VAC-02); cic_partial: the validation of CREATE INDEX CONCURRENTLY merges what the scan gave in windows of addresses and writes
# no temp file (R1-CREATE-02); par_scan: the images of a parallel scan are freed once the scan is set up (R1-READ-01).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -r /proc/self/status && -r /proc/self/schedstat ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
N1=16384
SCALES=(1 2 4)
BUDGET=524288
MWM=512kB
PAYLOAD="md5(g::text) || md5((g * 7)::text) || repeat('seg=' || lpad((g % 16)::text, 2, '0') || '|grp=' || lpad((g % 128)::text, 3, '0') || '|pad=0123456789abcdef|', 8)"

done_testing
node_init vc 47 "shared_preload_libraries = 'pg_sift'
wal_level = replica
autovacuum = off
shared_buffers = 64MB
max_wal_size = 1GB
max_parallel_workers_per_gather = 0
sift.async_maintenance = off
sift.test_create_format1 = off
sift.shared_cache_kb = 0"
node_start vc || bail "start failed"
sql vc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

D=$(dir vc)
declare -A previous
publication_work() {
	local family=$1 expected=$2 parts=$3 report work reads replay written
	report=$(awk -F'=' '
		/sift vacuum classification:/ { n++; parts += $2; if ($3+0 > peak) peak = $3+0; pages += $4; replay += $5 }
		/sift vacuum publication:/ { retired += $2; written += $3; vectors += $4; committed += $5 }
		END { print n+0,parts+0,peak+0,pages+0,replay+0,retired+0,written+0,vectors+0,committed+0 }
	' "$D/phase")
	local n count window retired vectors committed
	read -r n count window reads replay retired written vectors committed <<<"$report"
	diag "$family $parts classification: $count descriptors, window $window, $reads pages, $replay replay, $retired retired, $written written, $vectors vectors"
	check "$family $parts classifies once and retires each old page once" test "$n" -eq "$expected" -a "$count" -eq "$parts" -a "$window" -le 16 \
		-a "$reads" -eq "$retired" -a "$committed" -eq "$expected"
	if [[ $family == unpacked* ]]; then
		check "$family $parts writes one list and revalidates each vector" test "$written" -eq "$reads" -a "$vectors" -eq "$parts" -a "$replay" -eq 0
	fi
	if [[ $family == tiny-2.1-one ]]; then
		case $parts in
			4|16) check "$parts parts fit the checkpoint" test "$reads/$replay" = 1/0 ;;
			64) check "64 parts cross the delta threshold once" test "$reads/$replay" = 40/39; unset 'previous[$family]' ;;
			256) check "256 parts retain the same delta suffix" test "$reads/$replay" = 48/39 ;;
			1024) check "1024 parts retain the same delta suffix" test "$reads/$replay" = 79/39 ;;
		esac
	fi
	work=$((reads + replay + retired + written))
	if [[ -v previous[$family] ]]; then
		check "$family $parts list work stays within five times the preceding scale" test "$work" -le "$((5 * previous[$family]))"
	fi
	previous[$family]=$work
}

for fmt in 2.0 2.1; do
	for p in 8 32 128; do
		report=$(sql vc 2>"$D/phase" <<SQL
SET sift.format_version = '$fmt';
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
CREATE TABLE batches (id bigint PRIMARY KEY, payload bytea) USING sift_table WITH (autovacuum_enabled = false);
SELECT format('INSERT INTO batches SELECT g, (SELECT string_agg(sha256(int8send(64*g+j)), %L::bytea)
	FROM generate_series(1,36) j) FROM generate_series(%s,%s) g', '', i*64+1, i*64+64) FROM generate_series(0,$p-1) i \gexec
DELETE FROM batches WHERE id % 4 = 0;
CREATE TEMP TABLE oracle USING heap AS TABLE batches;
SELECT count(*) = $p AND count(DISTINCT part_id) = 1 AND count(DISTINCT min_xid::text) = $p
	AND bool_and(rows = 64 AND dead_rows = 16 AND bytes > 65536) AS geometry, max(part_gen) AS gen FROM sift.parts('batches') \gset
SELECT :'geometry'::bool;
SELECT count(*) = $p AND bool_and(NOT packed) FROM sift._test_f2_pack_info('batches',1,NULL);
SELECT manifest_version AS v FROM sift._test_f2_meta('batches') \gset
SET maintenance_work_mem = '1MB';
SELECT calls FROM sift._test_f2_compact_stats(true) \g /dev/null
SET client_min_messages = debug1;
VACUUM (TRUNCATE OFF) batches;
SET client_min_messages = warning;
SELECT rewrite_calls = $p AND join_calls = 0 AND deferred = 0 AND dead_dropped = 16*$p FROM sift._test_f2_compact_stats();
SELECT count(*) = $p AND bool_and(rows = 48 AND dead_rows = 0 AND part_gen > :gen) FROM sift.parts('batches');
SELECT NOT EXISTS ((TABLE oracle EXCEPT ALL TABLE batches) UNION ALL (TABLE batches EXCEPT ALL TABLE oracle));
SELECT NOT EXISTS (SELECT FROM sift.check('batches'));
SELECT manifest_version - :v FROM sift._test_f2_meta('batches');
DROP TABLE batches;
SQL
		) || bail "VACUUM $fmt $p failed"
		publication_work "unpacked-$fmt" 1 "$p"
		check "VACUUM $fmt replaces $p unpacked inputs with one publication (${report//$'\n'/ })" test "$report" = $'t\nt\nt\nt\nt\nt\n1'
	done
done

for fmt in 2.0 2.1; do
	for layout in one many; do
		scales=(16 64 256)
		[[ $fmt == 2.1 && $layout == one ]] && scales=(4 16 64 256 1024)
		for p in "${scales[@]}"; do
			partitions=1
			[[ $layout == many ]] && partitions=$p
			report=$(sql vc 2>"$D/phase" <<SQL
SET sift.format_version = '$fmt';
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
CREATE TABLE tiny (id bigint PRIMARY KEY, payload bytea) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift._test_f2_split_many('tiny',1,NULL,$partitions-1,1000) WHERE $partitions > 1 \g /dev/null
SELECT format('INSERT INTO tiny SELECT g, int8send(1) FROM generate_series(%s,%s) g', i*1000+1, i*1000+256)
	FROM generate_series(0,$p-1) i \gexec
SELECT count(*) = $p AND count(DISTINCT part_id) = $partitions AND count(DISTINCT min_xid::text) = $p
	AND bool_and(rows = 256 AND bytes < 2000) FROM sift.parts('tiny');
CREATE TEMP TABLE oracle USING heap AS TABLE tiny;
SELECT manifest_version AS v FROM sift._test_f2_meta('tiny') \gset
SELECT relfrozenxid::text::bigint AS x FROM pg_class WHERE oid = 'tiny'::regclass \gset
SET maintenance_work_mem = '1MB';
SET client_min_messages = debug1;
VACUUM (FREEZE, TRUNCATE OFF) tiny;
SET client_min_messages = warning;
SELECT manifest_version - :v = $partitions FROM sift._test_f2_meta('tiny');
SELECT bool_and(NOT unfrozen) FROM sift.parts('tiny');
SELECT relfrozenxid::text::bigint > :x FROM pg_class WHERE oid = 'tiny'::regclass;
SELECT NOT EXISTS ((TABLE oracle EXCEPT ALL TABLE tiny) UNION ALL (TABLE tiny EXCEPT ALL TABLE oracle));
SELECT NOT EXISTS (SELECT FROM sift.check('tiny'));
DROP TABLE tiny;
SQL
			) || bail "tiny $fmt $p/$partitions failed"
			publication_work "tiny-$fmt-$layout" "$partitions" "$p"
			check "FREEZE $fmt settles $p tiny parts in $partitions partitions" test "$report" = $'t\nt\nt\nt\nt\nt'
		done
	done
done

mixed=$(sql vc 2>"$D/phase" <<'SQL'
SET maintenance_work_mem = '8MB';
CREATE TABLE mixed (id bigint PRIMARY KEY, payload bytea) USING sift_table WITH (autovacuum_enabled = false);
SELECT format('INSERT INTO mixed SELECT g*10000+%s, (SELECT string_agg(sha256(int8send(64*g+j)), %L::bytea)
	FROM generate_series(1,36) j) FROM generate_series(1,64) g', i, '') FROM generate_series(1,2) i \gexec
SELECT format('INSERT INTO mixed SELECT g*1000+%s, int8send(1) FROM generate_series(1,256) g', 70-i) FROM generate_series(3,66) i \gexec
SELECT part_gen FROM sift.parts('mixed') WHERE bytes >= 16384 ORDER BY min_xid::text::bigint, part_gen LIMIT 1;
SELECT count(*) = 66 AND count(*) FILTER (WHERE bytes >= 16384) = 2 FROM sift.parts('mixed');
CREATE TEMP TABLE oracle USING heap AS TABLE mixed;
SET maintenance_work_mem = '1MB';
SELECT calls FROM sift._test_f2_compact_stats(true) \g /dev/null
SET client_min_messages = debug1;
VACUUM (FREEZE, TRUNCATE OFF) mixed;
SELECT rewrite_calls = 2 AND deferred = 0 FROM sift._test_f2_compact_stats();
SELECT NOT EXISTS ((TABLE oracle EXCEPT ALL TABLE mixed) UNION ALL (TABLE mixed EXCEPT ALL TABLE oracle));
SELECT NOT EXISTS (SELECT FROM sift.check('mixed'));
DROP TABLE mixed;
SQL
) || bail "mixed compaction failed"
check "two overlapping hosts keep their attached groups intact" test "${mixed#*$'\n'}" = $'t\nt\nt\nt'
check "the oldest host claims every overlapping stray" grep -q "sift vacuum host: generation=${mixed%%$'\n'*} attached=64" "$D/phase"
check "reverse key order goes through the external merge" grep -Eq 'sift vacuum merge: passes=[1-9]' "$D/phase"
check "all 64 strays were attached" grep -q 'sift vacuum attachments: strays=64 attached=64' "$D/phase"

start_vacuum() {
	local gate=$((5200 + $(phase SIFT_F2_GATE_COMPACT)))
	sess_open vc barrier
	sess_say barrier "SELECT pg_advisory_lock($gate); \\echo @@held"
	wait_for "grep -q '@@held' '$D/barrier.out'" 30 || bail "gate not held"
	(sess_unshare; sql vc "SET application_name = 'staged_vacuum'" "SET sift.test_phase_gate = 5200" "SET maintenance_work_mem = '1MB'" \
		"VACUUM (FREEZE, TRUNCATE OFF) staged") >"$D/vacuum.out" 2>&1 &
	vac=$!
	wait_for '[[ $(sess_count vc staged_vacuum "wait_event = '\''advisory'\''") == 1 ]]' 60 || bail "no staged outputs"
}

if [[ $(sql vc "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_phase_gate'") == 1 ]]; then
	sql vc <<'SQL' >/dev/null || bail "staged load failed"
CREATE TABLE staged (id bigint PRIMARY KEY, payload bytea) USING sift_table WITH (autovacuum_enabled = false);
SELECT format('INSERT INTO staged SELECT g, (SELECT string_agg(sha256(int8send(64*g+j)), %L::bytea)
	FROM generate_series(1,36) j) FROM generate_series(%s,%s) g', '', i*64+1, i*64+64) FROM generate_series(0,31) i \gexec
DELETE FROM staged WHERE id % 4 = 0;
CREATE TABLE control USING heap AS TABLE staged;
SQL
	version=$(sql vc "SELECT manifest_version FROM sift._test_f2_meta('staged')")
	start_vacuum
	check "staged VACUUM waits without a partition lock" test "$(sql vc "SELECT count(*) FROM sift.locks l JOIN pg_stat_activity a USING (pid)
		WHERE a.application_name = 'staged_vacuum' AND l.kind IN ('partition','compaction') AND l.granted")" = 0
	sql vc "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'staged_vacuum'" >/dev/null
	if wait "$vac"; then bail "staged vacuum survived cancellation"; fi
	sess_close barrier
	grep -q 'canceling statement due to user request' "$D/vacuum.out" || bail "unexpected vacuum error"
	check "cancel leaves the original manifest" test "$(sql vc "SELECT manifest_version FROM sift._test_f2_meta('staged')")" = "$version"
	check "cancel returns unpublished parts and list pages" test "$(sql vc "SELECT sift._test_f2_sweep('staged')")" = 0
	fault=$(sql vc "SET sift.test_dsm_fail = 'manifest_held'" "SET maintenance_work_mem = '1MB'" "VACUUM (FREEZE, TRUNCATE OFF) staged" 2>&1 || true)
	check "publication fault reached before the root switch" grep -q manifest_held <<<"$fault"
	check "failed switch keeps the old root and leaves no orphan" test "$(sql vc "SELECT manifest_version FROM sift._test_f2_meta('staged')" "SELECT sift._test_f2_sweep('staged')")" = "$version"$'\n0'
	sess_open vc reader
	sess_say reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM staged; \\echo @@snapshot"
	wait_for "grep -q '@@snapshot' '$D/reader.out'" 30 || bail "snapshot not held"
	start_vacuum
	appended=$(sql vc "CREATE FUNCTION pg_temp.dv_counts() RETURNS bigint[] LANGUAGE C AS 'pg_sift', 'sift_test_f2_dv_counters'" \
		"DELETE FROM staged WHERE id % 32 = 1" "DELETE FROM control WHERE id % 32 = 1" "SELECT (pg_temp.dv_counts())[2]") || bail "concurrent delete failed"
	check "concurrent writer appends to existing deletion vectors" test "$appended" -gt 0
	sess_close barrier
	wait "$vac" || bail "vacuum with concurrent delete failed"
	sess_say reader "SELECT 'visible=' || count(*) FROM staged WHERE id % 32 = 1; COMMIT;"
	sess_close reader
	check "old snapshot keeps the deleted row" grep -q 'visible=64' "$D/reader.out"
	check "publication preserves the intervening delete" test "$(sql vc "SELECT count(*) FROM staged WHERE id % 32 = 1")" = 0
	sql vc "VACUUM (FREEZE, TRUNCATE OFF) staged" >/dev/null || bail "retry failed"
	check "retry agrees with the heap" test "$(sql vc "SELECT count(*) FROM ((TABLE control EXCEPT ALL TABLE staged) UNION ALL (TABLE staged EXCEPT ALL TABLE control)) d")" = 0
	check "retry leaves no broken references or freeze debt" test "$(sql vc "SELECT count(*) FROM sift.check('staged')" "SELECT count(*) FROM sift.parts('staged') WHERE unfrozen")" = $'0\n0'
fi

rows_of() { echo $((N1 * $1)); }
load() { sql vc "SET maintenance_work_mem = '64MB'" "CREATE TABLE $1 (id bigint, k_lo int, payload text) USING sift_table" "INSERT INTO $1 SELECT g, g % 8, $PAYLOAD FROM generate_series(1, $2) g" >/dev/null; }
stats_now() { sql vc "SELECT pg_stat_clear_snapshot()" "SELECT temp_bytes || ' ' || (blks_hit + blks_read) FROM pg_stat_database WHERE datname = 'postgres'" | tail -n 1; }
unfrozen() { sql vc "SELECT count(*) FILTER (WHERE unfrozen) FROM sift.parts('$1')"; }
digest() { sql vc "SELECT count(*) || '/' || coalesce(sum(id), 0) FROM $1"; }
relfrozen() { sql vc "SELECT relfrozenxid::text::bigint FROM pg_class WHERE relname = '$1'"; }
field() { sed -n "s/^$1 //p" <<<"$MOUT" | tail -n 1; }
# the seconds the backend ran on a CPU (/proc/self/schedstat): the jobs that share the host take none of them
CPU="split_part(pg_read_file('/proc/self/schedstat'), ' ', 1)::numeric / 1e9"

# measure TABLE SETTINGS OPERATION...: one backend sets the settings, runs the operation between a memory peak and a clock, and tells the peak (kB), the bytes the scopes counted and the CPU seconds
measure() {
	local tbl=$1 settings=$2
	shift 2
	MOUT=$(sql vc "SET maintenance_work_mem = '$MWM'" "SET temp_file_limit = '1MB'" "$settings" "SELECT sift._test_thp_disable()" "SELECT sift._test_malloc_stats(true) IS NOT NULL" \
		"SELECT sift._test_mem_highwater(true) IS NULL" "SELECT 'SZ0 ' || pg_relation_size('$tbl')" "SELECT 'BASE ' || sift._test_rss_peak_start()" "SELECT 'T0 ' || $CPU" "$@" \
		"SELECT 'T1 ' || $CPU" "SELECT 'PEAK ' || sift._test_rss_peak_stop()" "SELECT 'SZ1 ' || pg_relation_size('$tbl')" \
		"SELECT 'EXACT ' || coalesce(sum(peak), 0) FROM sift._test_mem_highwater(false) WHERE parent IS NULL" 2>&1)
}

declare -A PEAK EXACT SECS IOB DISK want
TEMP=0
FAILED=
record() {
	local m=$1 before=$2 after
	after=$(stats_now)
	if [[ $MOUT != *"EXACT "* ]]; then
		FAILED="$FAILED $m: $(grep -m1 -E 'ERROR|FATAL' <<<"$MOUT" | cut -c1-100)"
		return 1
	fi
	PEAK[$m]=$(( $(field PEAK) - $(field BASE) ))
	EXACT[$m]=$(field EXACT)
	DISK[$m]=$(awk -v a="$(field SZ0)" -v b="$(field SZ1)" 'BEGIN { printf "%.3f", b / a }')
	SECS[$m]=$(awk -v a="$(field T0)" -v b="$(field T1)" 'BEGIN { printf "%.3f", b - a }')
	TEMP=$(( TEMP > ${after% *} - ${before% *} ? TEMP : ${after% *} - ${before% *} ))
	IOB[$m]=$(( ${after#* } - ${before#* } ))
}

# verdict CASE ALPHA_DISK: the table row of the case and ok / not ok on every threshold; a case that failed to run is the error it ended with
verdict() {
	local name=$1 disk=${2:--} row v
	if [[ -n $FAILED ]]; then
		row=$(printf 'GATE_ROW %-18s | FAIL [%s]' "$name" "${FAILED# }")
		diag "$row"
		not_ok "$name: $FAILED"
		FAILED=
		return
	fi
	row=$(awk -v n="$name" -v b="$BUDGET" -v tmp="$TEMP" -v disk="$disk" -v dn=$((N1 * 3)) \
		-v p1="${PEAK[1]}" -v p2="${PEAK[2]}" -v p4="${PEAK[4]}" -v e1="${EXACT[1]}" -v e2="${EXACT[2]}" -v e4="${EXACT[4]}" -v t1="${SECS[1]}" -v t4="${SECS[4]}" -v i1="${IOB[1]}" -v i4="${IOB[4]}" '
		function mx(a, c) { return a > c ? a : c }
		BEGIN {
			p1 *= 1024; p2 *= 1024; p4 *= 1024
			fr = mx(b, 2097152); fe = mx(b, 1048576)
			a_rss = mx(p4, fr) / mx(p1, fr); a_ex = mx(e4, fe) / mx(e1, fe)
			a = (e4 > 0 && a_ex > a_rss) ? a_ex : a_rss
			br = (p4 - p1) / dn; be = (e4 > 0) ? (e4 - e1) / dn : 0
			at = t4 / mx(t1, 0.05); ai = mx(i4, 200) / mx(i1, 200)
			bad = ""
			if (a > 1.20) bad = bad sprintf(" alpha_mem=%.2f>1.20", a)
			if (be > 2.0) bad = bad sprintf(" beta_exact=%.1f>2.0", be)
			if (br > 8.0) bad = bad sprintf(" beta_rss=%.1f>8.0", br)
			if (tmp > 0) bad = bad sprintf(" temp_bytes=%d>0", tmp)
			if (disk != "-" && disk > 2.0) bad = bad sprintf(" alpha_disk=%.2f>2.0", disk)
			if (at > 5.5) bad = bad sprintf(" alpha_time=%.2f>5.5", at)
			if (ai > 5.5) bad = bad sprintf(" alpha_io=%.2f>5.5", ai)
			printf "GATE_ROW %-14s | %6.1fMB | %6.1fMB | %6.1fMB | %5.2f | %6.1f | %6.1f | %d | %s | %5.2f (%.3fs, %.3fs) | io %5.2f | %s", n, p1 / 1048576, p2 / 1048576, p4 / 1048576, a, be, br, tmp, disk, at, t1, t4, ai, (bad == "" ? "PASS" : "FAIL [" substr(bad, 2) "]")
		}')
	diag "$row"
	if [[ $row == *" PASS" ]]; then ok "$name: constant memory, no temp file, linear time"; else not_ok "$name: ${row##*| }"; fi
	TEMP=0
}

burn_vblocks() {
	local b
	for ((b = 0; b < $2; b++)); do
		printf '%s\n' "BEGIN;" "COPY $1 FROM PROGRAM 'seq -f \"-%g,0,x\" 1 100' (DELIMITER ',');" "ROLLBACK;"
	done
}


# ---- vacuum_dead and vacuum_freeze: PROD-95-01
for kind in vacuum_dead vacuum_freeze; do
	for s in "${SCALES[@]}"; do
		t=${kind}_$s
		load "$t" "$(rows_of "$s")" || bail "load $t failed"
		[[ $kind == vacuum_dead ]] && { sql vc "DELETE FROM $t WHERE k_lo < 2" >/dev/null || bail "delete failed"; }
		want[$s]=$(digest "$t")
		before=$(stats_now)
		old_xid=$(relfrozen "$t")
		[[ $kind == vacuum_dead ]] && op="VACUUM $t" || op="VACUUM FREEZE $t"
		measure "$t" "SELECT 1" "$op"
		record "$s" "$before"
		if [[ -z $FAILED ]]; then
			[[ ${want[$s]} == "$(digest "$t")" ]] || FAILED="$FAILED $s: the rows changed"
			[[ $kind == vacuum_dead ]] || { [[ $(unfrozen "$t") == 0 && $(relfrozen "$t") -gt $old_xid ]] || FAILED="$FAILED $s: parts left unfrozen or relfrozenxid not moved"; }
		fi
	done
	verdict "$kind" "${DISK[4]:--}"
done

# ---- freeze_cap: a pass of VACUUM FREEZE is not stopped by sift.vacuum_rewrite_limit and relfrozenxid moves with it
CAP=freeze_cap
sql vc "SET maintenance_work_mem = '64MB'" "CREATE TABLE $CAP (id bigint, k_lo int, payload text) USING sift_table" >/dev/null || bail "create $CAP failed"
for q in 0 1 2 3; do
	sql vc "SET maintenance_work_mem = '64MB'" "INSERT INTO $CAP SELECT g, g % 8, $PAYLOAD FROM generate_series($((q * N1 + 1)), $(((q + 1) * N1))) g" >/dev/null || bail "insert $CAP failed"
done
over_budget=$(sql vc "SELECT count(*) FROM (SELECT part_id FROM sift.parts('$CAP') WHERE unfrozen
	GROUP BY part_id HAVING count(*) FILTER (WHERE greatest(rows * 64, bytes * 8) > $BUDGET) >= 2) p")
check "freeze_cap: one partition holds multiple unfrozen parts above the compaction budget" test "$over_budget" -gt 0
want_cap=$(digest $CAP)
xid=$(relfrozen $CAP)
xid0=$xid
monotonic=1
first_left=
rewritten_max=0
passes=0
while [[ $(unfrozen $CAP) != 0 && $passes -lt 12 ]]; do
	gen=$(sql vc "SELECT coalesce(max(part_gen), 0) FROM sift.parts('$CAP')")
	sql vc "SET maintenance_work_mem = '$MWM'" "SET sift.vacuum_rewrite_limit = 1" "VACUUM FREEZE $CAP" >/dev/null || bail "capped pass failed"
	passes=$((passes + 1))
	new_xid=$(relfrozen $CAP)
	((new_xid >= xid)) || monotonic=0
	xid=$new_xid
	written=$(sql vc "SELECT coalesce(sum(bytes), 0) FROM sift.parts('$CAP') WHERE part_gen > $gen")
	((written > rewritten_max)) && rewritten_max=$written
	[[ -n $first_left ]] || first_left=$(unfrozen $CAP)
done
diag "freeze_cap: $passes passes, first pass left $first_left unfrozen parts, $rewritten_max bytes written by a pass, relfrozenxid $xid"
check "freeze_cap: the first pass freezes every part whatever sift.vacuum_rewrite_limit says" test "${first_left:-1}" -eq 0
check "freeze_cap: one pass is enough ($passes)" test "$passes" -eq 1
check "freeze_cap: relfrozenxid never goes back and the pass moves it" test "$monotonic" == 1 -a "$xid" -gt "$xid0"
check "freeze_cap: the pass ends with every part frozen and the rows as they were" test "$(unfrozen $CAP)" == 0 -a "$(digest $CAP)" == "$want_cap"

# ---- vm_span: R1-VAC-02, a part that spans 8, 16 and 32 pages of the visibility map (a session that rolls back a COPY takes 8192 virtual blocks of the table for good; 4 of them are a page of the map)
for s in "${SCALES[@]}"; do
	t=vm_span_$s
	load "$t" "$(rows_of "$s")" || bail "load $t failed"
done
for s in "${SCALES[@]}"; do burn_vblocks "vm_span_$s" "$((32 * s))"; done | sql vc >/dev/null || bail "the burn of virtual blocks failed"
for s in "${SCALES[@]}"; do
	t=vm_span_$s
	sql vc "SET maintenance_work_mem = '1GB'" "INSERT INTO $t SELECT g + $(rows_of "$s"), g % 8, $PAYLOAD FROM generate_series(1, $(rows_of "$s")) g" "VACUUM FREEZE $t" >/dev/null || bail "vm_span $s prepare failed"
	want[$s]=$(digest "$t")
	before=$(stats_now)
	measure "$t" "SELECT 1" "VACUUM $t"
	record "$s" "$before"
	[[ ${want[$s]} == "$(digest "$t")" ]] || FAILED="$FAILED $s: the rows changed"
done
verdict vm_span

# ---- cic_partial: R1-CREATE-02, a partial index whose validation has nothing to merge with
for s in "${SCALES[@]}"; do
	t=cic_$s
	n=$(rows_of "$s")
	load "$t" "$n" || bail "load $t failed"
	before=$(stats_now)
	measure "$t" "SET maintenance_work_mem = '1MB'" "CREATE INDEX CONCURRENTLY ${t}_i ON $t USING btree (k_lo) WHERE id > $((n - 100))"
	record "$s" "$before"
	if [[ -z $FAILED ]]; then
		via_index=$(sql vc "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SELECT count(*) FROM $t WHERE id > $((n - 100)) AND k_lo >= 0")
		[[ $via_index == 100 ]] || FAILED="$FAILED $s: the index finds $via_index of 100 rows"
	fi
done
verdict cic_partial

# ---- par_scan: R1-READ-01, twenty parallel scans in one transaction leave nothing in the memory of the transaction
declare -A LEAK
CTX="SELECT 'TTC ' || sum(used_bytes) FROM pg_backend_memory_contexts WHERE name = 'TopTransactionContext'"
for s in "${SCALES[@]}"; do
	t=par_scan_$s
	load "$t" "$(rows_of "$s")" || bail "load $t failed"
	scans=()
	for _ in $(seq 20); do scans+=("SELECT count(*), sum(length(payload)) FROM $t"); done
	out=$(sql vc "SET sift.enable_agg = off" "SET max_parallel_workers_per_gather = 2" "SET parallel_setup_cost = 0" "SET parallel_tuple_cost = 0" \
		"SET min_parallel_table_scan_size = 0" "SET debug_parallel_query = on" "BEGIN" "$CTX" "${scans[@]}" "$CTX" "COMMIT" 2>&1)
	LEAK[$s]=$(sed -n 's/^TTC //p' <<<"$out" | awk 'NR == 1 { a = $1 } END { print $1 - a }')
done
diag "par_scan: bytes of TopTransactionContext left by 20 parallel scans: 1x ${LEAK[1]}, 2x ${LEAK[2]}, 4x ${LEAK[4]}"
check "par_scan: twenty parallel scans leave under 2 KB in the transaction at every size" test "${LEAK[1]:-9999999}" -lt 2048 -a "${LEAK[2]:-9999999}" -lt 2048 -a "${LEAK[4]:-9999999}" -lt 2048

finish
