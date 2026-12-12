#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 36
for mode in generic custom; do
	preload=
	[[ $mode != custom ]] || preload=pg_sift
	offset=1
	[[ $mode != custom ]] || offset=2
	node_init "$mode" "$offset" "shared_preload_libraries = '$preload'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 0"
	node_start "$mode" || bail "start $mode"
	out=$(sql "$mode" <<'SQL'
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION dblink;
CREATE TABLE events (id integer PRIMARY KEY, quantity integer);
CREATE INDEX events_idx ON events USING sift_col (id, quantity) WITH (track_changes = 'id');
SELECT format('dbname=%L user=%L port=%L host=%L', current_database(), current_user, current_setting('port'),
              split_part(current_setting('unix_socket_directories'), ',', 1)) AS conn \gset
SELECT dblink_connect('older', :'conn') AS connected_older, dblink_connect('newer', :'conn') AS connected_newer \gset
SELECT dblink_exec('older', 'BEGIN') AS began \gset
SELECT xid FROM dblink('older', 'SELECT pg_current_xact_id()::text::bigint') AS older(xid bigint) \gset older_
SELECT dblink_exec('newer', 'BEGIN') AS began \gset
SELECT xid FROM dblink('newer', 'SELECT pg_current_xact_id()::text::bigint') AS newer(xid bigint) \gset newer_
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9000, 1, 64, 1, :older_xid);
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9100, 1, 64, 1, :newer_xid);
SELECT sift._test_f2_pending('events_idx', 1, NULL);
SELECT dblink_exec('newer', 'COMMIT') AS committed \gset
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9200, 1, 1, 1, 0);
SELECT sift._test_f2_pending('events_idx', 1, NULL);
SELECT first_block AS waiting_blk FROM sift.col_extents('events_idx') WHERE what = 'pend_del' AND NOT pending \gset
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9200, 2, 1, 1, 0);
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9200, 3, 1, 1, 0);
SELECT sift._test_f2_pending('events_idx', 1, NULL);
SELECT 'stable=' || EXISTS (SELECT FROM sift.col_extents('events_idx')
                             WHERE what = 'pend_del' AND NOT pending AND first_block = :waiting_blk);
SELECT dblink_exec('older', 'COMMIT') AS committed \gset
SELECT sift._test_f2_delete('events_idx', 1, NULL, 9200, 4, 1, 1, 0);
SELECT sift._test_f2_pending('events_idx', 1, NULL);
SQL
	) || bail "$mode workload failed"
	counts=()
	while IFS= read -r count; do counts+=("$count"); done < <(grep '^recs=' <<<"$out")
	diag "$mode pending records and pages: ${counts[*]}"
	check "$mode: both XIDs share one waiting page" test "${counts[0]:-}" = 'recs=128 pages=1'
	check "$mode: newer XID clears while older XID is in progress" test "${counts[1]:-}" = 'recs=64 pages=1'
	check "$mode: two new deletes leave the blocked records on their waiting page" test "${counts[2]:-}" = 'recs=66 pages=2'
	check "$mode: later appends preserve the blocked page's block number" grep -Fxq stable=true <<<"$out"
	check "$mode: the remaining waiting tail drains when its XID clears" test "${counts[3]:-}" = 'recs=0 pages=0'
	slab=$(sql "$mode" <<'SQL'
CREATE TABLE slab_events (id integer PRIMARY KEY, quantity integer);
INSERT INTO slab_events SELECT -i, i FROM generate_series(1, 9000) i;
CREATE INDEX slab_events_idx ON slab_events USING sift_col (id, quantity) WITH (track_changes = 'id');
SELECT 'directory=' || sift._test_f2_l0_hot_promote('slab_events_idx', true);
INSERT INTO slab_events SELECT i, i FROM generate_series(1, 150) i;
DELETE FROM slab_events WHERE id BETWEEN 1 AND 64;
SELECT sift._test_f2_pending('slab_events_idx', 1, NULL);
SELECT first_block AS waiting_blk FROM sift.col_extents('slab_events_idx') WHERE what = 'pend_del' AND NOT pending \gset
DELETE FROM slab_events WHERE id = 65;
DELETE FROM slab_events WHERE id = 66;
SELECT sift._test_f2_pending('slab_events_idx', 1, NULL);
SELECT 'stable=' || EXISTS (SELECT FROM sift.col_extents('slab_events_idx')
                             WHERE what = 'pend_del' AND NOT pending AND first_block = :waiting_blk);
DO $$
BEGIN
  FOR i IN 0..141 LOOP
    DELETE FROM slab_events WHERE id BETWEEN -i * 63 - 63 AND -i * 63 - 1;
    COMMIT;
    EXIT WHEN sift._test_f2_pending('slab_events_idx', 1, NULL) = 'recs=0 pages=0';
  END LOOP;
END
$$;
SELECT sift._test_f2_pending('slab_events_idx', 1, NULL);
SELECT 'drained=' || (sift._test_f2_pending('slab_events_idx', 1, NULL) = 'recs=0 pages=0');
SELECT 'clean=' || NOT EXISTS (SELECT FROM sift.check('slab_events_idx', true));
SQL
	) || bail "$mode slab workload failed"
	diag "$mode slab pending records and pages: $(grep '^recs=' <<<"$slab" | tr '\n' ' ')"
	check "$mode: bulk delete waits on a directory slab" test "$(grep -E '^(directory=|recs=64 )' <<<"$slab")" = $'directory=true\nrecs=64 pages=1'
	check "$mode: single-row deletes leave the slab-waiting page in place" grep -Fxq stable=true <<<"$slab"
	check "$mode: single-row deletes append on a normal page" grep -Fxq recs=66\ pages=2 <<<"$slab"
	check "$mode: the buffer drains and the index is sound without a manual slab flush" test "$(grep -E '^(drained=|clean=)' <<<"$slab")" = $'drained=true\nclean=true'

	sql "$mode" <<'SQL' >/dev/null || bail "$mode hot-flush race setup failed"
CREATE TABLE hot_flush_race (id integer PRIMARY KEY, quantity integer);
INSERT INTO hot_flush_race SELECT -i, i FROM generate_series(1, 9000) i;
CREATE INDEX hot_flush_race_idx ON hot_flush_race USING sift_col (id, quantity) WITH (track_changes = 'id');
SELECT sift._test_f2_l0_hot_promote('hot_flush_race_idx', true);
INSERT INTO hot_flush_race SELECT i, i FROM generate_series(1, 150) i;
DELETE FROM hot_flush_race WHERE id BETWEEN 1 AND 64;
DO $$
BEGIN
  FOR i IN 0..111 LOOP
    DELETE FROM hot_flush_race WHERE id BETWEEN -i * 63 - 63 AND -i * 63 - 1;
    COMMIT;
  END LOOP;
END
$$;
SQL
	D=$(dir "$mode")
	G=$((7100 + offset * 100))
	H=$((7150 + offset * 100))
	waiting_advisory() { sql "$mode" "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid) WHERE a.query LIKE '$1%' AND l.locktype = 'advisory' AND NOT l.granted AND l.objid = $2"; }
	waiting_on_flush() { sql "$mode" "SELECT count(*) FROM sift.locks l JOIN pg_stat_activity a USING (pid)
		WHERE a.query LIKE 'DELETE FROM hot_flush_race%' AND a.wait_event = 'advisory' AND NOT l.granted
		  AND l.relation = 'hot_flush_race_idx'::regclass AND l.kind = 'slab flush' AND l.detail = 'partition 1'"; }
	rm -f "$D/del.rc" "$D/flush.rc" "$D/del.out" "$D/flush.out" "$D/gate.out"
	sess_open "$mode" gate
	sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SLAB_FLUSH)))), pg_advisory_lock($((H + $(phase SIFT_F2_GATE_HOT_FLUSH)))); \\echo held"
	wait_for "grep -q '^held$' '$D/gate.out'" 30 || bail "$mode gate locks not acquired"
	(sql "$mode" "LOAD 'pg_sift'" "SET sift.test_phase_gate = $G" \
		"DELETE FROM hot_flush_race WHERE id BETWEEN -112 * 63 - 63 AND -112 * 63 - 1" \
		>"$D/del.out" 2>&1; echo $? >"$D/del.rc") &
	wait_for "[[ \$(waiting_advisory 'DELETE FROM hot_flush_race' $((G + $(phase SIFT_F2_GATE_SLAB_FLUSH)))) == 1 ]]" 30 || bail "$mode forced delete did not reach SIFT_F2_GATE_SLAB_FLUSH"
	(sql "$mode" "LOAD 'pg_sift'" "SET sift.test_phase_gate = $H" \
		"SELECT sift._test_f2_slab_flush('hot_flush_race_idx'::regclass, 1::int8, NULL::int8)" \
		>"$D/flush.out" 2>&1; echo $? >"$D/flush.rc") &
	wait_for "[[ \$(waiting_advisory 'SELECT sift._test_f2_slab_flush' $((H + $(phase SIFT_F2_GATE_HOT_FLUSH)))) == 1 ]]" 30 || bail "$mode concurrent hot flush did not reach SIFT_F2_GATE_HOT_FLUSH"
	sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_SLAB_FLUSH))));"
	check "$mode: forced delete waits on flush lock when concurrent hot flush moved the directory" \
		wait_for "[[ \$(waiting_on_flush) == 1 ]]" 30
	sess_say gate "SELECT pg_advisory_unlock($((H + $(phase SIFT_F2_GATE_HOT_FLUSH))));"
	wait_for "[[ -f '$D/del.rc' && -f '$D/flush.rc' ]]" 60 || bail "$mode forced delete or hot flush did not finish"
	sess_close gate
	check "$mode: concurrent hot flush and forced delete both succeed" test "$(cat "$D/del.rc") $(cat "$D/flush.rc")" = "0 0"
	race_out=$(sql "$mode" <<'SQL'
SELECT 'pend=' || sift._test_f2_pending('hot_flush_race_idx', 1, NULL);
SELECT 'clean=' || NOT EXISTS (SELECT FROM sift.check('hot_flush_race_idx', true));
SET sift.enable_agg = off;
SET sift.enable_col_scan = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) || ':' || sum(quantity) AS idx_sum FROM hot_flush_race WHERE id <> 0 \gset
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_seqscan = on;
SELECT 'same=' || ((count(*) || ':' || sum(quantity)) = :'idx_sum') FROM hot_flush_race WHERE id <> 0;
SQL
	) || bail "$mode hot-flush race verification query failed"
	check "$mode: forced chain drains after concurrent hot flush releases flush lock" grep -Fxq "pend=recs=0 pages=0" <<<"$race_out"
	check "$mode: index verifies and matches heap after concurrent hot-flush drain" test "$(grep -E '^(clean=|same=)' <<<"$race_out")" = $'clean=true\nsame=true'

	sql "$mode" <<'SQL' >/dev/null || bail "$mode hot-flush empty-publish race setup failed"
CREATE TABLE hot_flush_empty_race (id integer PRIMARY KEY, quantity integer);
INSERT INTO hot_flush_empty_race SELECT -i, i FROM generate_series(1, 9000) i;
CREATE INDEX hot_flush_empty_race_idx ON hot_flush_empty_race USING sift_col (id, quantity) WITH (track_changes = 'id');
SELECT sift._test_f2_l0_hot_promote('hot_flush_empty_race_idx', true);
INSERT INTO hot_flush_empty_race SELECT i, i FROM generate_series(1, 150) i;
DELETE FROM hot_flush_empty_race WHERE id BETWEEN 1 AND 64;
DO $$
BEGIN
  FOR i IN 0..111 LOOP
    DELETE FROM hot_flush_empty_race WHERE id BETWEEN -i * 63 - 63 AND -i * 63 - 1;
    COMMIT;
  END LOOP;
END
$$;
SQL
	rm -f "$D/del2.rc" "$D/flush2.rc" "$D/del2.out" "$D/flush2.out" "$D/gate2.out"
	sess_open "$mode" gate2
	sess_say gate2 "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SLAB_FLUSH)))), pg_advisory_lock($((G + $(phase SIFT_F2_GATE_DEL_FINISH)))), pg_advisory_lock($((H + $(phase SIFT_F2_GATE_HOT_FLUSH)))); \\echo held"
	wait_for "grep -q '^held$' '$D/gate2.out'" 30 || bail "$mode empty-publish gate locks not acquired"
	(sql "$mode" "LOAD 'pg_sift'" "SET sift.test_phase_gate = $G" \
		"DELETE FROM hot_flush_empty_race WHERE id BETWEEN -112 * 63 - 63 AND -112 * 63 - 1" \
		>"$D/del2.out" 2>&1; echo $? >"$D/del2.rc") &
	wait_for "[[ \$(waiting_advisory 'DELETE FROM hot_flush_empty_race' $((G + $(phase SIFT_F2_GATE_SLAB_FLUSH)))) == 1 ]]" 30 || bail "$mode forced delete did not reach SIFT_F2_GATE_SLAB_FLUSH (empty-publish)"
	(sql "$mode" "LOAD 'pg_sift'" "SET sift.test_phase_gate = $H" \
		"SELECT sift._test_f2_slab_flush('hot_flush_empty_race_idx'::regclass, 1::int8, NULL::int8)" \
		>"$D/flush2.out" 2>&1; echo $? >"$D/flush2.rc") &
	wait_for "[[ \$(waiting_advisory 'SELECT sift._test_f2_slab_flush' $((H + $(phase SIFT_F2_GATE_HOT_FLUSH)))) == 1 ]]" 30 || bail "$mode concurrent hot flush did not reach SIFT_F2_GATE_HOT_FLUSH (empty-publish)"
	sess_say gate2 "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_SLAB_FLUSH))));"
	check "$mode: forced delete pauses after sift_del_bulk while concurrent hot flush holds flush lock" \
		wait_for "[[ \$(waiting_advisory 'DELETE FROM hot_flush_empty_race' $((G + $(phase SIFT_F2_GATE_DEL_FINISH)))) == 1 ]]" 30
	sess_say gate2 "SELECT pg_advisory_unlock($((H + $(phase SIFT_F2_GATE_HOT_FLUSH))));"
	check "$mode: concurrent hot flush finishes before next_forced_slab_blocker" \
		wait_for "[[ -f '$D/flush2.rc' ]]" 30
	sess_say gate2 "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_DEL_FINISH))));"
	wait_for "[[ -f '$D/del2.rc' ]]" 60 || bail "$mode forced delete did not finish (empty-publish)"
	sess_close gate2
	check "$mode: forced delete and hot flush across empty publish window both succeed" test "$(cat "$D/del2.rc") $(cat "$D/flush2.rc")" = "0 0"
	race2_out=$(sql "$mode" <<'SQL'
SELECT 'pend=' || sift._test_f2_pending('hot_flush_empty_race_idx', 1, NULL);
SELECT 'clean=' || NOT EXISTS (SELECT FROM sift.check('hot_flush_empty_race_idx', true));
SET sift.enable_agg = off;
SET sift.enable_col_scan = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*) || ':' || sum(quantity) AS idx_sum FROM hot_flush_empty_race WHERE id <> 0 \gset
SET sift.enable_col_scan = off;
SET enable_indexscan = off;
SET enable_seqscan = on;
SELECT 'same=' || ((count(*) || ':' || sum(quantity)) = :'idx_sum') FROM hot_flush_empty_race WHERE id <> 0;
SQL
	) || bail "$mode hot-flush empty-publish race verification query failed"
	check "$mode: forced chain drains after hot flush publishes empty slab in finish window" grep -Fxq "pend=recs=0 pages=0" <<<"$race2_out"
	check "$mode: index verifies and matches heap after empty publish window drain" test "$(grep -E '^(clean=|same=)' <<<"$race2_out")" = $'clean=true\nsame=true'
done
finish
