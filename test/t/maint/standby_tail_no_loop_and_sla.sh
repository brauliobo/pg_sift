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
node_clone primary standby 2 "hot_standby_feedback = off"
done_tail() { [[ $(sql primary "SELECT last_skip FROM sift.activity(true)
	WHERE job = 'tail_shrink' AND kind = 'completed'") == standby_stream ]]; }
size_before=$(sql primary "SELECT pg_relation_size('t_col')")
filenode=$(sql primary "SELECT pg_relation_filenode('t_col')")
tap_tx_hold primary gate "SELECT pg_advisory_lock(43026)"
sql primary "SELECT sift._test_maint_enqueue('t_col'::regclass::oid, 8)" >/dev/null || bail "enqueue failed"
tap_tx_wait_blocked primary || bail "tail shrink did not reach the truncate gate"
check "the gated worker holds the truncate lock and no standby is connected yet" test "$(sql primary 	"SELECT EXISTS (SELECT FROM pg_locks l JOIN sift.activity(true) a USING (pid)
	 WHERE a.kind = 'worker' AND a.job = 'tail_shrink' AND l.relation = 't_col'::regclass
	   AND l.mode = 'AccessExclusiveLock' AND l.granted)
	 AND NOT EXISTS (SELECT FROM pg_stat_replication)")" = t
node_start standby || bail "standby start failed"
catchup primary standby || bail "standby did not catch up"
check "the standby starts streaming while the worker still holds the truncate lock" test "$(sql primary 	"SELECT count(*) FROM pg_stat_replication WHERE state = 'streaming'")" = 1
lsn=$(sql primary "SELECT pg_current_wal_insert_lsn()" "INSERT INTO wal_marker VALUES (1)")
tap_tx_release gate
check "tail shrink completes with standby_stream" wait_for done_tail 20
check "a standby arriving after reclamation prevents the physical truncation" test "$(sql primary \
	"SELECT pg_relation_size('t_col')")" = "$size_before"
check "default activity omits completed rows" test "$(sql primary "SELECT count(*) FROM sift.activity() WHERE kind = 'completed'")" = 0
check "summary activity reports the standby blocker" test "$(sql primary "SELECT last_skip FROM sift.activity() WHERE kind = 'summary'")" = standby_stream
check "the late standby prevents both page and truncate WAL after reclamation" test "$(sql primary "CHECKPOINT" \
	"SELECT NOT EXISTS (SELECT FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn())
		 WHERE relfilenode = $filenode)
	 AND NOT EXISTS (SELECT FROM pg_get_wal_records_info('$lsn', pg_current_wal_flush_lsn())
		 WHERE resource_manager = 'Storage' AND record_type = 'TRUNCATE')")" = t
catchup primary standby || bail "standby did not replay WAL markers"

d=$(dir standby)
printf '%s\n' 'SELECT sum(v) FROM t WHERE id BETWEEN 1 AND 3000;' >"$d/read.sql"
bench() {
	PGAPPNAME=sift_standby_probe PGOPTIONS="-c enable_seqscan=off" pgbench -n -M prepared -c 1 -j 1 -t 512 \
		-h "$(node_sock standby)" -p "$(port standby)" -U postgres -f "$d/read.sql" -l --log-prefix "$d/$1" postgres
}
p99() { awk '{print $3}' "$d/$1".* | sort -n | sed -n '507p'; }
bench idle >"$d/idle.out" || bail "idle read benchmark failed"
bench burst >"$d/burst.out" &
reader=$!
reading() { [[ $(sql standby "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'sift_standby_probe'") == 1 ]]; }
wait_for reading 10 || bail "the standby reader did not start"
sql primary "INSERT INTO t SELECT g, g FROM generate_series(10001, 10250) g" >/dev/null || bail "insert failed"
wait "$reader" || bail "concurrent read benchmark failed"
idle_p99=$(p99 idle)
burst_p99=$(p99 burst)
diag "standby p99 was $idle_p99 us idle and $burst_p99 us during the burst"
check "standby read p99 stays under twice idle" test "$burst_p99" -lt "$((2 * idle_p99))"
check "the burst stays under 16 MB of replay lag" test "$(sql primary \
	"SELECT bool_and(pg_wal_lsn_diff(pg_current_wal_insert_lsn(), replay_lsn) < 16777216) FROM pg_stat_replication")" = t
catchup primary standby || bail "standby did not replay the burst"
check "the standby reads the burst through the index" test "$(sql standby "SET enable_seqscan = off" \
	"SELECT count(*) FROM t WHERE id > 10000")" = 250
finish
