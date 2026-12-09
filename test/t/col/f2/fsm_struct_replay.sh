#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 18
pending() { sql "$1" "SELECT struct_pending_blocks FROM sift.status('cow_idx')"; }
change_rows() { sql "$1" "UPDATE cow_rows SET a = ARRAY[0, id] WHERE id BETWEEN $2 AND $3" >/dev/null; }

for lane in 0 1; do
	p=c2primary$lane
	s=c2standby$lane
	preload=
	[[ $lane == 0 ]] || preload=pg_sift
	node_init "$p" "$((lane * 2 + 1))" "wal_level = replica
max_wal_senders = 4
autovacuum = off
shared_preload_libraries = '$preload'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.format_version = '2.$lane'"
	node_start "$p" || bail "start primary"
	sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_walinspect;
\ir test/common/sql/col/f2/cow_workload.sql
SQL
	node_clone "$p" "$s" "$((lane * 2 + 2))" "hot_standby_feedback = on
wal_receiver_status_interval = 1s"
	node_start "$s" || bail "start standby"
	catchup "$p" "$s" || bail "baseline replay"
	sql "$s" "SELECT pg_wal_replay_pause()" >/dev/null || bail "pause replay"
	wait_for "[[ \$(sql '$s' 'SELECT pg_get_wal_replay_pause_state()') == paused ]]" 30 || bail "replay did not pause"

	change_rows "$p" 1 200 || bail "churn while paused"
	lsn=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
	sql "$p" "SELECT sift._test_f2_reclaim('cow_idx')" >/dev/null || bail "primary reclaim during pause"
	check "2.$lane keeps structural pages while replay is paused" test "$(pending "$p")" -gt 0
	sql "$s" "SELECT pg_wal_replay_resume()" >/dev/null || bail "resume replay"
	wait_for "[[ \$(sql '$p' \"SELECT bool_and(replay_lsn >= '$lsn') FROM pg_stat_replication\") == t ]]" 30 || bail "replay feedback did not advance"

	archive=$(dir "$p")/received
	mkdir "$archive"
	PGAPPNAME=my_custom_wal_archiver pg_receivewal --no-loop --synchronous --status-interval=1 \
		-h "$(node_sock "$p")" -p "$(port "$p")" -U postgres -D "$archive" >"$archive.log" 2>&1 &
	receiver=$!
	recv="SELECT count(*) FROM pg_stat_replication WHERE application_name = 'my_custom_wal_archiver' AND flush_lsn IS NOT NULL AND replay_lsn IS NULL"
	wait_for "[[ \$(sql '$p' \"$recv\") == 1 ]]" 30 || bail "receive-only client did not report"
	check "2.$lane the standby retained a valid replay location" test "$(sql "$p" "SELECT count(*) FROM pg_stat_replication WHERE replay_lsn >= '$lsn'")" = 1
	sql "$p" "SELECT sift._test_f2_reclaim('cow_idx')" >/dev/null || bail "primary reclaim with receiver"
	check "2.$lane drains structural pages while pg_receivewal is connected" test "$(pending "$p")" = 0
	check "2.$lane receive-only client stayed connected during reclaim" test "$(sql "$p" "$recv")" = 1
	check "2.$lane standby replays structural reuse" catchup "$p" "$s"
	check "2.$lane standby agrees on queue and indexed rows" test "$(sql "$s" "SELECT struct_pending_blocks FROM sift.status('cow_idx')" "SET enable_seqscan=off" "SELECT count(*) FROM cow_rows WHERE v >= 0")" = $'0\n20000'
	wal_type=$(sql "$p" "SELECT count(*) > 0 FROM pg_get_wal_records_info('$lsn', pg_current_wal_flush_lsn()) WHERE record_type = 'STRUCT_REUSE'")
	want=f
	[[ $lane == 0 ]] || want=t
	check "2.$lane emits STRUCT_REUSE when custom WAL is available" test "$wal_type" = "$want"

	change_rows "$p" 201 700 &
	writer=$!
	overlap="WITH e AS MATERIALIZED (SELECT * FROM sift.col_extents('cow_idx'))
SELECT EXISTS (SELECT FROM e p JOIN e l ON p.first_block < l.first_block + l.nblocks AND l.first_block < p.first_block + p.nblocks WHERE p.pending AND NOT l.pending)"
	out=$(sql "$p" "$overlap" "$overlap" "$overlap" "$overlap" "$overlap")
	wait "$writer" || bail "concurrent writer"
	catchup "$p" "$s" || bail "concurrent writer replay"
	check "2.$lane ownership inspection has no dual classification" test "$out" = $'f\nf\nf\nf\nf'
	check "2.$lane replayed allocator and manifest pass sift.check" test "$(sql "$s" "SELECT count(*) FROM sift.check('cow_idx', true)")" = 0
	kill "$receiver"
	wait "$receiver" || :
done

finish
