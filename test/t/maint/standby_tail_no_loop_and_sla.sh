#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10
node_init primary 1 "wal_level = replica
max_wal_senders = 4
sift.async_maintenance = on
sift.test_create_format1 = off
sift.test_phase_gate = 43000
autovacuum = off"
node_start primary || bail "primary start failed"
sql primary "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pg_walinspect" \
	"CREATE TABLE t (id int, v bigint)" "CREATE TABLE wal_marker (id int)" \
	"INSERT INTO t SELECT g, g FROM generate_series(1, 10000) g" \
	"CREATE INDEX t_col ON t USING sift_col (id, v)" \
	"SELECT sift._test_f2_extend_file('t_col', 256)" >/dev/null || bail "setup failed"
read_table=t
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	read_table=t_f1
	sql primary "CREATE TABLE t_f1 AS TABLE t" "SET sift.test_create_format1 = on" \
		"CREATE INDEX t_f1_col ON t_f1 USING sift_col (id, v)" >/dev/null || bail "F1 reader setup failed"
fi
read_query="SELECT sum(v) FROM $read_table WHERE id BETWEEN 1 AND 3000"
# A scan row resumes replay, spins until the queued burst has replayed and pauses replay again: the index WAL replays
# between the first and the last row of the open scan, and the scan reads no page while replay runs.
sql primary "CREATE FUNCTION scan_row_replays(target pg_lsn) RETURNS boolean LANGUAGE plpgsql AS \$\$
BEGIN
	IF current_setting('standby_scan.first') = '' THEN
		PERFORM set_config('standby_scan.first', pg_last_wal_replay_lsn()::text, false);
		IF target IS NOT NULL THEN
			PERFORM pg_wal_replay_resume();
			WHILE pg_last_wal_replay_lsn() < target LOOP NULL; END LOOP;
			PERFORM pg_wal_replay_pause();
			WHILE pg_get_wal_replay_pause_state() <> 'paused' AND pg_last_wal_replay_lsn() < pg_last_wal_receive_lsn() LOOP
				NULL;
			END LOOP;
		END IF;
	END IF;
	PERFORM set_config('standby_scan.last', pg_last_wal_replay_lsn()::text, false);
	RETURN true;
END \$\$" "CREATE FUNCTION standby_probe(tag text, targets pg_lsn[]) RETURNS void LANGUAGE plpgsql AS \$\$
DECLARE
	target pg_lsn;
	plan jsonb;
	indexed boolean := true;
	buffers int := 0;
	reads int := 0;
	misses int;
BEGIN
	FOREACH target IN ARRAY targets LOOP
		PERFORM set_config('standby_scan.first', '', false);
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) $read_query AND scan_row_replays('
			|| quote_nullable(target) || '::pg_lsn)' INTO plan;
		IF target IS NOT NULL THEN
			RAISE NOTICE 'scan % % %', tag, current_setting('standby_scan.first'), current_setting('standby_scan.last');
		END IF;
		indexed := indexed AND jsonb_path_exists(plan, 'strict \$.** ? ((@.\"Node Type\" == \"Index Scan\" ||
			@.\"Node Type\" == \"Index Only Scan\") && @.\"Index Name\" == \$index && @.Filter starts with \"scan_row_replays(\")',
			jsonb_build_object('index', '${read_table}_col'));
		misses := (plan#>>'{0,Plan,Shared Read Blocks}')::int + (plan#>>'{0,Planning,Shared Read Blocks}')::int;
		buffers := greatest(buffers, misses + (plan#>>'{0,Plan,Shared Hit Blocks}')::int + (plan#>>'{0,Planning,Shared Hit Blocks}')::int);
		reads := greatest(reads, misses);
	END LOOP;
	IF NOT indexed THEN
		RAISE NOTICE 'unexpected plan % %', tag, plan#>'{0,Plan}';
	END IF;
	RAISE NOTICE 'probe % % % %', tag, buffers, reads, indexed;
END \$\$" "CREATE FUNCTION standby_observe(tag text, reader int) RETURNS void LANGUAGE plpgsql AS \$\$
DECLARE
	a record;
	replay record;
	seen boolean := false;
	waits text[] := '{}';
	event text;
BEGIN
	LOOP
		PERFORM pg_stat_clear_snapshot();
		SELECT * INTO a FROM pg_stat_get_activity(reader);
		EXIT WHEN NOT FOUND;
		CONTINUE WHEN a.query NOT LIKE '/* standby probe ' || tag || ' */%';
		EXIT WHEN a.state <> 'active';
		seen := true;
		SELECT * INTO replay FROM pg_stat_get_activity(NULL) WHERE backend_type = 'startup';
		event := CASE
			WHEN a.wait_event_type IN ('Lock', 'BufferPin', 'Timeout') OR a.wait_event = 'BufferContent'
				THEN 'read ' || a.wait_event_type || ':' || a.wait_event
			WHEN replay.wait_event_type IN ('Lock', 'BufferPin') OR replay.wait_event LIKE 'RecoveryConflict%'
				THEN 'replay ' || replay.wait_event_type || ':' || replay.wait_event END;
		IF event IS NOT NULL AND NOT event = ANY(waits) THEN
			waits := array_append(waits, event);
			RAISE NOTICE 'standby probe % waited on %', tag, event;
		END IF;
	END LOOP;
	RAISE NOTICE 'observer % seen=%', tag, seen;
END \$\$" >/dev/null || bail "probe functions failed"
node_clone primary standby 2 "hot_standby_feedback = off
max_standby_streaming_delay = -1"
done_tail() { [[ $(sql primary "SELECT last_skip FROM sift.activity(true)
	WHERE job = 'tail_shrink' AND kind = 'completed'") == standby_stream ]]; }
size_before=$(sql primary "SELECT pg_relation_size('t_col')")
filenode=$(sql primary "SELECT pg_relation_filenode('t_col')")
tap_tx_hold primary gate "SELECT pg_advisory_lock($((43000 + $(phase SIFT_F2_GATE_TRUNCATE))))"
sql primary "SELECT sift._test_maint_enqueue('t_col'::regclass::oid, 8)" >/dev/null || bail "enqueue failed"
tap_tx_wait_blocked primary || bail "tail shrink did not reach the truncate gate"
check "the gated worker holds the truncate lock and no standby is connected yet" test "$(sql primary 	"SELECT EXISTS (SELECT FROM pg_locks l JOIN sift.activity(true) a USING (pid)
	 WHERE a.kind = 'worker' AND a.job = 'tail_shrink' AND l.relation = 't_col'::regclass
	   AND l.mode = 'AccessExclusiveLock' AND l.granted)
	 AND NOT EXISTS (SELECT FROM pg_stat_replication)")" = t
node_start standby || bail "standby start failed"
catchup primary standby || bail "standby did not catch up"
check "the standby starts streaming while the worker still holds the truncate lock" test "$(sql primary 	"SELECT count(*) FROM pg_stat_replication WHERE state = 'streaming'")" = 1
sql standby "SELECT pg_wal_replay_pause()" >/dev/null || bail "standby replay pause failed"
sql primary "SELECT count(*) FROM (SELECT pg_logical_emit_message(true, 'sla_lag', repeat('x', 1048576)) FROM generate_series(1, 68)) s" >/dev/null || bail "emit lag WAL failed"
wait_for "[[ \$(sql primary \"SELECT coalesce(pg_wal_lsn_diff(pg_current_wal_insert_lsn(), replay_lsn)::bigint, 0) >= 67108864 FROM pg_stat_replication LIMIT 1\") == t ]]" 20 || bail "standby lag did not exceed 64 MiB"
lsn=$(sql primary "SELECT pg_current_wal_insert_lsn()" "INSERT INTO wal_marker VALUES (1)")
tap_tx_release gate
check "tail shrink completes with standby_stream" wait_for done_tail 20
check "a lagging standby arriving after reclamation prevents the physical truncation" test "$(sql primary \
	"SELECT pg_relation_size('t_col')")" = "$size_before"
check "default activity omits completed rows" test "$(sql primary "SELECT count(*) FROM sift.activity() WHERE kind = 'completed'")" = 0
check "summary activity reports the standby blocker" test "$(sql primary "SELECT last_skip FROM sift.activity() WHERE kind = 'summary'")" = standby_stream
check "the lagging standby prevents both page and truncate WAL after reclamation" test "$(sql primary "CHECKPOINT" \
	"SELECT NOT EXISTS (SELECT FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn())
		 WHERE relfilenode = $filenode)
	 AND NOT EXISTS (SELECT FROM pg_get_wal_records_info('$lsn', pg_current_wal_flush_lsn())
		 WHERE resource_manager = 'Storage' AND record_type = 'TRUNCATE')")" = t
# Stop background maintenance before resuming replay and running the burst probes,
# so async tail_shrink on the extended t_col cannot emit an AccessExclusiveLock
# into the burst WAL stream and deadlock with the standby reader (streaming delay = -1).
sql primary "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "disable maintenance failed"
wait_for "[[ \$(sql primary \"SELECT current_setting('sift.async_maintenance') = 'off' AND NOT EXISTS (SELECT 1 FROM sift.activity() WHERE kind = 'worker')\") == t ]]" 15 \
	|| bail "maintenance workers did not stop"
sql standby "SELECT pg_wal_replay_resume()" >/dev/null || bail "standby replay resume failed"
catchup primary standby || bail "standby did not replay WAL markers"

d=$(dir standby)
BURST_SIZES=(64 256)
read_probe() { sess_say reader "/* standby probe $1 */ SELECT standby_probe('$1', ARRAY[$2]::pg_lsn[]);
\\echo $1"; }
observe_probe() {
	sess_say observer "/* observe $1 */ SELECT standby_observe('$1', $reader_pid);
\\echo $1"
	wait_for "running standby '/* observe $1 */%'" 15 || bail "read observer did not start"
}

sess_open standby reader
sess_open standby observer
sess_say observer '\set ON_ERROR_STOP on'
sess_say reader "\\set ON_ERROR_STOP on
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT pg_backend_pid();"
wait_for "grep -qxE '[0-9]+' '$d/reader.out'" 15 || bail "reader did not start"
reader_pid=$(grep -xE '[0-9]+' "$d/reader.out")
read_probe idle NULL
wait_for "grep -qx idle '$d/reader.out'" 15 || bail "idle read did not finish"
read -r idle cold_reads idle_indexed < <(sed -n 's/^NOTICE:  probe idle //p' "$d/reader.out") || bail "idle scan did not report buffers"
diag "cold idle scan: sift index $idle_indexed, shared buffers $idle, shared reads $cold_reads"

lo=10001
previous_buffers=$idle
read_ok=true
[[ $idle_indexed == t ]] || read_ok=false
replay_lag=()
read_filenode=$(sql primary "SELECT pg_relation_filenode('${read_table}_col')")
for n in "${BURST_SIZES[@]}"; do
	tag=burst-$n
	hi=$((lo + n - 1))
	sql standby "SELECT pg_wal_replay_pause()" >/dev/null || bail "could not queue the burst for replay"
	# Separate commits interleave index WAL with heap WAL throughout the queued burst.
	rows_per_commit=$((n / 4))
	writes=()
	for ((start = lo; start <= hi; start += rows_per_commit)); do
		writes+=("INSERT INTO $read_table SELECT g, g FROM generate_series($start, $((start + rows_per_commit - 1))) g")
	done
	end=$(sql primary "${writes[@]}" "SELECT pg_current_wal_flush_lsn()") || bail "primary burst failed"
	wait_for "[[ \$(sql standby \"SELECT pg_get_wal_replay_pause_state() = 'paused' AND pg_last_wal_receive_lsn() >= '$end'\") == t ]]" 15 \
		|| bail "standby did not receive the paused burst"
	replay_lag+=("$(sql standby "SELECT pg_wal_lsn_diff(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()) < 16777216")")
	# The first scan replays the burst from inside; the second reads the committed tail.
	observe_probe "$tag"
	read_probe "$tag" "'$end', NULL"
	wait_for "grep -qx '$tag' '$d/reader.out' && grep -qx '$tag' '$d/observer.out'" 15 || bail "$tag reader and observer did not finish"
	grep -q "observer $tag seen=t" "$d/observer.out" || read_ok=false
	read -r burst reads indexed < <(sed -n "s/^NOTICE:  probe $tag //p" "$d/reader.out") || bail "$tag did not report buffers"
	read -r before after < <(sed -n "s/^NOTICE:  scan $tag //p" "$d/reader.out") || bail "$tag did not report its replay window"
	index_wal=$(sql primary "SELECT CASE WHEN '$after'::pg_lsn > '$before' THEN EXISTS (SELECT FROM
	    pg_get_wal_block_info('$before', '$after', false) WHERE relfilenode = $read_filenode AND end_lsn <= '$end') ELSE false END") \
		|| bail "$tag WAL inspection failed"
	[[ $index_wal == t && $indexed == t ]] && ((burst > 0 && burst <= 2 * previous_buffers)) || read_ok=false
	diag "burst $n rows: scan rows saw replay $before to $after (target $end), index WAL $index_wal"
	diag "burst $n rows: sift index $indexed, shared buffers $burst (previous $previous_buffers), shared reads $reads"
	previous_buffers=$burst
	lo=$((hi + 1))
done
sql standby "SELECT pg_wal_replay_resume()" >/dev/null || bail "could not resume replay"
sess_close reader || bail "read session failed"
sess_close observer || bail "read observer failed"
waits=$(grep -c 'standby probe .* waited on' "$d/observer.out")
diag "standby read or replay waits: $waits"
if [[ $read_ok == false ]]; then
	sed -n 's/^NOTICE:  unexpected plan /# unexpected plan /p' "$d/reader.out"
fi
if ((waits > 0)); then diag "$(grep 'standby probe .* waited on' "$d/observer.out")"; fi
check "standby Sift index scans stay open across index WAL replay without waits and at most double the buffers at each scale" \
	test "$read_ok:$waits" = true:0
check "the bursts stay under 16 MB of replay lag" test "$(printf '%s\n' "${replay_lag[@]}" | sort -u)" = t
check "the standby reads the burst through the index" test "$(sql standby "SET enable_seqscan = off" \
	"SELECT count(*) FROM $read_table WHERE id > 10000")" = "$((lo - 10001))"
finish
