#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 50
G=7200
for minor in 0 1; do
	p=packed$minor
	s=replica$minor
	preload=
	[[ $minor == 0 ]] || preload=pg_sift
	node_init "$p" "$((minor * 2 + 1))" "wal_level = replica
max_wal_senders = 4
shared_preload_libraries = '$preload'
autovacuum = off
sift.async_maintenance = off
sift.format_version = '2.$minor'"
	node_start "$p" || bail "start failed"
	sql "$p" <<'SQL' >/dev/null || bail "packed setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE TABLE events (id bigint, label text, val bigint, tag bigint);
CREATE INDEX events_idx ON events USING sift_col (id, label, val, tag) WITH (key_order = 'id');
SELECT sift._test_f2_add_part('events_idx', 1, NULL, 8, g * 100, g * 100 + 1, 0, 1)
FROM generate_series(1, 272) g;
SELECT sift._test_f2_pack_tails('events_idx');
SQL
	sql "$p" <<'SQL' >/dev/null || bail "shared slot setup"
CREATE TABLE samples(id bigint, label text, val bigint, tag bigint);
CREATE INDEX samples_idx ON samples USING sift_col(id, label, val, tag) WITH (key_order = 'id');
SELECT sift._test_f2_split('samples_idx',1,NULL,1000);
CREATE PROCEDURE prepare_samples() LANGUAGE plpgsql AS $$
BEGIN
 FOR g IN 0..2 LOOP
  INSERT INTO samples SELECT i * 1000 + g * 100 + k, 'item', k, g FROM generate_series(0,1) i, generate_series(1,8) k;
  COMMIT;
  PERFORM sift._test_f2_slab_flush('samples_idx',part_id,key_lo) FROM sift._test_f2_partitions('samples_idx');
  PERFORM sift._test_f2_compact('samples_idx',e.part_id,e.key_lo,ARRAY[d.part_gen])
  FROM sift._test_f2_partitions('samples_idx') e, LATERAL sift._test_f2_parts('samples_idx',e.part_id,e.key_lo) d
  WHERE d.level=0;
  COMMIT;
 END LOOP;
END $$;
CALL prepare_samples();
SQL
	lower="sift._test_f2_pack_info('samples_idx',1,NULL)"
	upper="sift._test_f2_pack_info('samples_idx',2,1000)"
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_COMPACT))))"
	sql "$p" "SET sift.test_phase_gate = $G" "SELECT done FROM sift._test_f2_compact('samples_idx',1,NULL,ARRAY(SELECT part_gen FROM $lower LIMIT 2))" >"$(dir "$p")/compact.out" 2>&1 &
	writer=$!
	tap_tx_wait_blocked "$p" || bail "no compact candidate"
	check "2.$minor accepts only the unlocked partition" test "$(sql "$p" "SELECT sift._test_f2_pack_tails('samples_idx')" "SELECT count(*) FROM $lower WHERE packed" "SELECT count(*) FROM $upper WHERE packed")" = $'3\n0\n3'
	tap_tx_release gate
	wait "$writer" || bail "lower compact"
	check "2.$minor revalidates across the concurrent swap" test "$(cat "$(dir "$p")/compact.out")" = t
	old=$(sql "$p" "SELECT min(header_blk) FROM $upper WHERE packed")
	sql "$p" "SELECT sift._test_f2_merge('samples_idx',1,NULL,2,1000)" >/dev/null || bail "merge"
	tap_tx_hold "$p" reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM $lower"
	check "2.$minor replaces all merged packed slots" test "$(sql "$p" "SELECT done FROM sift._test_f2_compact('samples_idx',1,NULL,ARRAY(SELECT part_gen FROM $lower WHERE packed))")" = t
	held="SELECT sift._test_f2_pack_pending('samples_idx',$old)"
	sql "$p" "SELECT pg_current_xact_id()" "SELECT sift._test_f2_reclaim('samples_idx')" >/dev/null
	check "2.$minor local snapshot independently holds the page" test "$(sql "$p" "$held")" = 1
	tap_tx_release reader
	sql "$p" "SELECT pg_current_xact_id()" "SELECT sift._test_f2_reclaim('samples_idx')" >/dev/null
	check "2.$minor last reader releases the page" test "$(sql "$p" "$held")" = 0
	sql "$p" "SELECT sift.col_verify('samples_idx',true)" >/dev/null || bail "verify after partial acceptance"
	reuse=$(sql "$p" "CREATE TEMP TABLE taken AS SELECT sift._test_f2_meta_alloc('samples_idx') AS blk FROM generate_series(1,(SELECT high_water FROM sift._test_f2_meta('samples_idx')))" "SELECT count(*) FROM taken WHERE blk=$old")
	check "2.$minor allocator reuses that physical page once" test "$reuse" = 1
	sql "$p" "DROP TABLE samples" >/dev/null
	info="sift._test_f2_pack_info('events_idx', 1, NULL)"
	check "2.$minor has more packed inputs than one sort window" test "$(sql "$p" "SELECT count(*) FROM $info WHERE packed")" = 272
	check "2.$minor moves live owner paths before truncation" test "$(sql "$p" "SELECT sift._test_f2_pack_rehome('events_idx') >= 5")" = t
	blk=$(sql "$p" "SELECT min(header_blk) FROM $info WHERE packed")
	pending="SELECT sift._test_f2_pack_pending('events_idx', $blk)"
	drain="SELECT sift._test_f2_pack_drain('events_idx')"
	add="SELECT sift._test_f2_add_part('events_idx', 1, NULL, 8, g * 100, g * 100 + 1, 0, 1)"
	sql "$p" "$add FROM generate_series(273, 785) g" >/dev/null || bail "overflow setup"
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_MANIFEST))))"
	sql "$p" "SET sift.test_phase_gate = $G" "$drain" >"$(dir "$p")/stale.out" 2>&1 &
	writer=$!
	tap_tx_wait_blocked "$p" || bail "no staged candidate"
	sql "$p" "$add FROM generate_series(786, 786) g" >/dev/null || bail "change the list"
	tap_tx_release gate
	wait "$writer" || bail "stale candidate failed"
	check "2.$minor rejects a changed list" test "$(cat "$(dir "$p")/stale.out")" = f
	check "2.$minor stale publication kept the packed block" test "$(sql "$p" "$pending")" = 0
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_MANIFEST))))"
	sql "$p" "SET application_name='packed_cancel'" "SET sift.test_phase_gate = $G" "$drain" >"$(dir "$p")/cancel.out" 2>&1 &
	writer=$!
	tap_tx_wait_blocked "$p" || bail "no cancellation gate"
	sql "$p" "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name='packed_cancel'" >/dev/null
	wait "$writer" && bail "cancelled publication succeeded"
	tap_tx_release gate
	check "2.$minor cancelled the staged replacement" grep -q 'canceling statement' "$(dir "$p")/cancel.out"
	sql "$p" "SET sift.test_dsm_fail='manifest_held'" "$drain" >"$(dir "$p")/abort.out" 2>&1 && bail "pre-publication failure did not fire"
	check "2.$minor reached failure with both roots prepared" grep -q 'manifest_held' "$(dir "$p")/abort.out"
	check "2.$minor abort kept all descriptors" test "$(sql "$p" "SELECT count(*) FROM $info")" = 786
	check "2.$minor pre-publication cleanup left no orphan" test "$(sql "$p" "SELECT sift._test_f2_sweep('events_idx')")" = 0
	node_clone "$p" "$s" "$((minor * 2 + 2))" "hot_standby_feedback = off
wal_receiver_status_interval = 1s"
	node_start "$s" || bail "start standby"
	catchup "$p" "$s" || bail "baseline replay"
	sql "$s" "SELECT pg_wal_replay_pause()" >/dev/null
	wait_for "[[ \$(sql '$s' 'SELECT pg_get_wal_replay_pause_state()') == paused ]]" 30 || bail "standby did not pause"
	tap_tx_hold "$p" reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM $info"
	result=$(sql "$p" "BEGIN" "$drain" "ROLLBACK" "SELECT staged >= 2 AND spill_written > 0 AND spill_read = spill_written AND peak <= 65536 FROM sift._test_f2_pack_stats()")
	check "2.$minor streamed slots and linked detached retirement pages" test "$result" = $'t\nt'
	check "2.$minor physical publication survives SQL abort" test "$(sql "$p" "SELECT count(*) FROM $info WHERE NOT packed")" = 1
	reclaim="SELECT sift._test_f2_reclaim('events_idx')"
	sql "$p" "SELECT pg_current_xact_id()" "$reclaim" >/dev/null
	check "2.$minor old snapshot keeps one quarantine entry" test "$(sql "$p" "$pending")" = 1
	tap_tx_release reader
	sql "$p" "SELECT pg_current_xact_id()" "$reclaim" >/dev/null
	check "2.$minor replay still holds the packed block" test "$(sql "$p" "$pending")" = 1
	check "2.$minor standby reads the previous owners" test "$(sql "$s" "SELECT count(*) FROM $info WHERE packed")" = 272
	sql "$s" "SELECT pg_wal_replay_resume()" >/dev/null
	lsn=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
	wait_for "[[ \$(sql '$p' \"SELECT bool_and(replay_lsn >= '$lsn') FROM pg_stat_replication\") == t ]]" 60 || bail "missing replay acknowledgement"
	sql "$p" "$reclaim" >/dev/null
	check "2.$minor release follows both fences" test "$(sql "$p" "$pending")" = 0
	catchup "$p" "$s" || bail "retirement replay"
	check "2.$minor standby agrees after release" test "$(sql "$s" "SELECT count(*) FROM $info" "$pending")" = $'1\n0'
	check "2.$minor quarantine empty after draining the metadata pool" test "$(sql "$p" "SELECT sift._test_f2_fsm('events_idx') LIKE '%queue=0/0 %' AND pg_current_xact_id() IS NOT NULL")" = t
	lsn=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
	wait_for "[[ \$(sql '$p' \"SELECT pg_current_wal_flush_lsn() >= '$lsn'\") == t ]]" 30 || bail "pool drain was not flushed"
	node_stop "$s"
	pg_ctl -D "$(dir "$p")/data" -m immediate -w stop >/dev/null || bail "stop primary"
	node_start "$p" || bail "recover primary"
	check "2.$minor crash recovery keeps the published list" test "$(sql "$p" "SELECT count(*) FROM $info WHERE NOT packed")" = 1
	check "2.$minor recovered an empty owner root" test "$(sql "$p" "SELECT sift._test_f2_pack_rehome('events_idx')")" = 0
	check "2.$minor recovery has no orphan" test "$(sql "$p" "SELECT sift._test_f2_sweep('events_idx')")" = 0
done
finish
