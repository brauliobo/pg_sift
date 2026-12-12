#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 60
node_init epochs 1 "shared_preload_libraries = 'pg_sift,pg_stat_statements'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.max_maint_workers = 0
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
maintenance_work_mem = '8MB'
work_mem = '4MB'
jit = off"
node_start epochs || bail "start failed"
sql epochs <<'SQL' || bail "extension setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_stat_statements;
CREATE FUNCTION epoch_stats(OUT active int, OUT registrations bigint, OUT samples bigint, OUT checked bigint,
	OUT conflicts bigint, OUT reader_blocked bigint, OUT replay_blocked bigint, OUT meta_locks bigint, OUT overflows bigint)
AS '$libdir/pg_sift', 'sift_test_f2_epoch_stats' LANGUAGE C;
CREATE FUNCTION epoch_leave(regclass) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_epoch_leave' LANGUAGE C STRICT;
CREATE FUNCTION epoch_unwind(regclass, boolean) RETURNS boolean
AS '$libdir/pg_sift', 'sift_test_f2_epoch_unwind' LANGUAGE C STRICT;
SQL
check "8 KiB pages, serial maintenance and no standby" test "$(sql epochs "SELECT current_setting('block_size'),
	current_setting('maintenance_work_mem'), current_setting('work_mem'), current_setting('max_parallel_maintenance_workers'),
	current_setting('sift.max_maint_workers'), count(*) FROM pg_stat_replication")" = '8192|8MB|4MB|0|0|0'
pending() { sql epochs "SELECT struct_pending_blocks FROM sift.status('$1')"; }
gate=7900
lock=$((gate + $(phase SIFT_F2_GATE_KLL_VIEW)))
query="SELECT sift.approx_percentile('sample', 'v', 1)"
for format in 2.0 2.1; do
	sql epochs "SET sift.format_version = '$format'" \
		'CREATE TABLE sample (id int, v int) WITH (fillfactor = 50)' \
		'INSERT INTO sample SELECT i, i FROM generate_series(1, 1024) i' \
		"CREATE INDEX sample_col ON sample USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)')" \
		'VACUUM (FREEZE, ANALYZE) sample' 'UPDATE sample SET v = 10000 WHERE id = 42' || bail "reader setup"

	tap_tx_hold epochs gate "SELECT pg_advisory_lock($lock)"
	log="$(dir epochs)/reader.out"
	sql epochs "SET sift.test_phase_gate = $gate" "$query" >"$log" 2>&1 &
	reader=$!
	tap_tx_wait_blocked epochs || bail "quantile reader did not reach its view"
	out=$(sql epochs "SELECT done AND rows_in = rows_out FROM sift._test_f2_compact('sample_col', 1, NULL,
		ARRAY(SELECT part_gen FROM sift.parts('sample_col')))" "VACUUM sample" \
		"SELECT active = 0 AND reader_blocked > 0 AND conflicts > 0 AND replay_blocked = 0 FROM epoch_stats()") || bail "compact sample"
	protected=$(pending sample_col)
	check "$format compaction retires protected pages ($protected)" test "$out" = $'t\nt' -a "$protected" -gt 0

	for n in 8 32 128; do
		out=$(sql epochs <<SQL
SET sift.format_version = '$format';
CREATE TABLE changes (id int PRIMARY KEY, a int[]) WITH (fillfactor = 50);
INSERT INTO changes SELECT i, ARRAY[i, i + 1] FROM generate_series(1, 1024) i;
CREATE INDEX changes_col ON changes USING sift_col (id, a) WITH (key_order = 'id', track_changes = 'id', paths = 'a[] int4');
VACUUM (FREEZE, ANALYZE) changes;
SELECT epoch_unwind('sample_col', false) AS released, epoch_unwind('changes_col', false) AS free \gset
SELECT samples AS s, checked AS c, conflicts AS hits, reader_blocked AS blocked, meta_locks AS locks FROM epoch_stats() \gset
SELECT manifest_version AS initial FROM sift._test_f2_meta('changes_col') \gset
SELECT pg_stat_statements_reset() AS reset \gset
SELECT count(sift._test_f2_scopes('changes_col', 0, 0)) AS edits FROM generate_series(1, $n) \gset
SELECT f.major || '.' || f.minor, m.manifest_version - :initial, struct_pending_blocks, :'released', :'free',
	(SELECT mapped_bytes FROM sift.shared_memory() WHERE name = 'sift_struct_epoch')
FROM sift.index_format('changes_col') f, sift._test_f2_meta('changes_col') m, sift.status('changes_col');
VACUUM changes;
SELECT active, samples - :s, checked - :c, conflicts - :hits, reader_blocked - :blocked, replay_blocked, meta_locks - :locks,
	sum(calls), sum(temp_blks_read), sum(temp_blks_written), sum(shared_blks_hit), sum(shared_blks_read),
	sum(shared_blks_dirtied), sum(shared_blks_written), sum(wal_bytes)
FROM epoch_stats(), pg_stat_statements
WHERE query LIKE 'SELECT count(sift._test_f2_scopes%' OR query = 'VACUUM changes'
GROUP BY active, samples, checked, conflicts, reader_blocked, replay_blocked, meta_locks;
SQL
		) || bail "publish changes"
		IFS='|' read -r actual versions queued released free bytes <<<"$out"
		IFS='|' read -r active samples checked hits blocked replay locks calls reads writes io <<<"${out#*$'\n'}"
		left=$(pending changes_col)
		diag "$format $n edits and VACUUM shared hit/read/dirty/write and WAL bytes $io, $locks metapage locks, $bytes registry bytes"
		if [[ $n == 8 ]]; then first_bytes=$bytes; fi
		check "$format $n publications check $checked slots in $samples floor samples" \
			test "$active|$hits|$blocked|$replay|$calls|$reads|$writes" = '0|0|0|0|2|0|0' -a "$samples" -gt 0 -a "$checked" -eq "$samples"
		check "$format $n edits publish $versions roots and retire $queued blocks" test "$actual|$versions" = "$format|$n" -a "$queued" -gt 0
		check "$format VACUUM drains unrelated pages ($left left) and preserves the reader" \
			test "$left|$(pending sample_col)|$released|$free|$bytes" = "0|$protected|f|t|$first_bytes" -a "$bytes" -gt 0
		out=$(sql epochs <<'SQL'
CREATE TEMP TABLE twin AS SELECT i AS id, ARRAY[i, i + 1] AS a FROM generate_series(1, 1024) i;
SET enable_seqscan = off;
WITH actual AS MATERIALIZED (SELECT * FROM changes WHERE id > 0)
SELECT count(*) FROM ((TABLE twin EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE twin)) diff;
SELECT count(*) FROM sift.check('changes_col', true);
SQL
		) || bail "compare changes"
		check "$format changed index matches the heap and passes ownership checks" test "$out" = $'0\n0'
		sql epochs "DROP TABLE changes" || bail "drop changes"
	done
	tap_tx_release gate
	wait "$reader" || bail "quantile failed"
	check "$format reads the patched maximum" test "$(cat "$log")" = 10000
	out=$(sql epochs 'VACUUM sample' "SELECT epoch_unwind('sample_col', false), count(*) FROM sift.check('sample_col', true)") || bail "check sample"
	check "$format drains after reader exit" test "$out|$(pending sample_col)" = 't|0|0'
	tap_tx_hold epochs gate "SELECT pg_advisory_lock($lock)"
	sess_open epochs cancel
	sess_say cancel "BEGIN; SAVEPOINT undo; SET LOCAL sift.test_phase_gate = $gate; $query;"
	tap_tx_wait_blocked epochs || bail "cancelled reader did not capture its root"
	check "$format cancels the gated reader" test "$(sql epochs "SELECT pg_cancel_backend(pid) FROM pg_locks
		WHERE locktype = 'advisory' AND objid = $lock AND NOT granted")" = t
	sess_say cancel "ROLLBACK TO undo; SELECT active FROM epoch_stats(); $query; ROLLBACK;"
	sess_close cancel
	tap_tx_release gate
	check "$format rollback releases the reader and the backend reads again" test "$(tail -2 "$(dir epochs)/cancel.out")" = $'0\n10000'
	sql epochs "DROP TABLE sample" || bail "drop sample"
done
for format in 2.0 2.1; do
	sql epochs <<SQL || bail "partition setup"
SET sift.format_version = '$format';
CREATE TABLE readings (id int) PARTITION BY LIST (id);
SELECT format('CREATE TABLE reading_%s PARTITION OF readings FOR VALUES IN (%s)', i, i)
FROM generate_series(1, 16) i \gexec
INSERT INTO readings SELECT i FROM generate_series(1, 16) i;
SELECT format('CREATE INDEX reading_idx_%s ON reading_%s USING sift_col (id)', i, i)
FROM generate_series(1, 16) i \gexec
CREATE TABLE unrelated (id int);
INSERT INTO unrelated VALUES (1);
CREATE INDEX unrelated_idx ON unrelated USING sift_col (id);
VACUUM (FREEZE, ANALYZE) readings, unrelated;
CREATE VIEW monitored(ord, idx) AS VALUES
	(1, 'reading_idx_1'::regclass), (2, 'reading_idx_16'::regclass), (3, 'unrelated_idx'::regclass);
SQL
	enroll="SELECT count(DISTINCT child), sum(id), bool_and(epoch_unwind(idx, true))
		FROM (SELECT r.tableoid AS child, id, indexrelid AS idx FROM readings r JOIN pg_index ON indrelid = r.tableoid
		      ORDER BY id) AS ordered"
	out=$(sql epochs "WITH children AS MATERIALIZED (
		SELECT indexrelid FROM pg_partition_tree('readings') t JOIN pg_index i ON i.indrelid = t.relid WHERE t.isleaf)
		SELECT count(*) FROM children CROSS JOIN LATERAL sift.index_format(indexrelid) f
		WHERE f.major || '.' || f.minor = '$format'") || bail "partition formats"
	check "$format all sixteen partitions have an index in the requested format" test "$out" = 16
	log="$(dir epochs)/wide.out"
	sess_open epochs wide
	sess_say wide "BEGIN; $enroll; SELECT 'full', active, overflows FROM epoch_stats();"
	wait_for "grep -q '^full|' '$log'" 60 || bail "partition reads: $(tail -4 "$log")"
	check "$format one query holds 16 readers and enters overflow once" test "$(cat "$log")" = $'16|136|t\nfull|16|1'

	sql epochs "SELECT sift._test_f2_scopes(idx, 0, 0) FROM monitored" >/dev/null || bail "publish during overflow"
	for depth in 16 9 8; do
		if [[ $depth != 16 ]]; then
			sess_say wide "SELECT count(epoch_leave(idx)) FROM (SELECT ('reading_idx_' || i)::regclass AS idx
				FROM generate_series($previous, $((depth + 1)), -1) i ORDER BY i DESC) files;
				SELECT 'held', active, overflows FROM epoch_stats();"
			wait_for "grep -qx 'held|$depth|1' '$log'" 60 || bail "unwind: $(tail -4 "$log")"
		fi
		previous=$depth
		out=$(sql epochs "SELECT sift._test_f2_reclaim(idx) FROM monitored" \
			"SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord)
			 FROM monitored CROSS JOIN LATERAL sift.status(idx)") || bail "reclaim at $depth"
		want=111
		[[ $depth != 8 ]] || want=100
		check "$format $depth readers retain the right pages in the first, last and unrelated indexes" test "${out##*$'\n'}" = "$want"
	done
	sess_say wide "COMMIT; SELECT 'clear', active FROM epoch_stats();"
	tap_tx_hold epochs exiting "SET application_name = 'partition_reader'; BEGIN; $enroll"
	sql epochs "SELECT sift._test_f2_scopes('unrelated_idx', 0, 0)" "VACUUM unrelated" >/dev/null || bail "publish before exit"
	held=$(pending unrelated_idx)
	tap_tx_release exiting
	wait_for "[[ \$(sess_count epochs partition_reader true) == 0 ]]" 60 || bail "partition reader did not exit"
	sql epochs "VACUUM unrelated" || bail "drain after exit"
	check "$format backend exit clears overflow" test "$held" -gt 0 -a "$(pending unrelated_idx)" = 0
	sess_close wide
	check "$format the first eight registrations clear on commit" test "$(tail -1 "$log")" = 'clear|0'
	out=$(sql epochs "VACUUM readings, unrelated" "SELECT sum(struct_pending_blocks)
		FROM monitored CROSS JOIN LATERAL sift.status(idx)") || bail "drain all"
	check "$format drains all three indexes" test "$out" = 0
	for ending in COMMIT ROLLBACK; do
		out=$(sql epochs "BEGIN" "$enroll" "$ending" "SELECT active, overflows FROM epoch_stats()") || bail "$ending during overflow"
		check "$format $ending clears overflow" test "$out" = $'16|136|t\n0|1'
	done
	sql epochs "DROP VIEW monitored" "DROP TABLE readings, unrelated" || bail "drop partitions"
done
out=$(sql epochs <<'SQL'
CREATE TABLE nested (id int, v int);
INSERT INTO nested SELECT i, i FROM generate_series(1, 1024) i;
CREATE INDEX nested_1 ON nested USING sift_col (id, v) WITH (key_order = 'id', sketches = 'kll(v)');
CREATE TABLE other (id int);
SELECT format('CREATE INDEX nested_%s ON other USING sift_col (id)', i) FROM generate_series(2, 9) i \gexec
BEGIN;
SELECT bool_and(epoch_unwind(('nested_' || i)::regclass, true)) FROM generate_series(1, 8) i;
SELECT sift._test_f2_scopes('nested_1', 0, 0) AS published \gset
SELECT registrations AS initial FROM epoch_stats() \gset
SELECT sift.approx_percentile('nested', 'v', 1);
SELECT active, registrations - :initial FROM epoch_stats();
SELECT sift._test_f2_reclaim('nested_1') AS reclaimed \gset
SELECT struct_pending_blocks > 0 FROM sift.status('nested_1');
SELECT meta_locks AS locks FROM epoch_stats() \gset
SELECT checked AS previous FROM epoch_stats() \gset
SELECT epoch_unwind('nested_9', false) AS absent \gset
SELECT active, meta_locks - :locks, checked - :previous, :'absent' FROM epoch_stats();
SELECT count(*) FROM generate_series(1, 9) i WHERE NOT epoch_unwind(('nested_' || i)::regclass, false);
ROLLBACK;
SELECT active FROM epoch_stats();
BEGIN;
SELECT epoch_unwind('nested_1', true);
SELECT pg_relation_filenode('nested_1') AS old_file \gset
SAVEPOINT original;
REINDEX INDEX nested_1;
SELECT pg_relation_filenode('nested_1') <> :old_file, epoch_unwind('nested_1', false);
ROLLBACK TO original;
SELECT pg_relation_filenode('nested_1') = :old_file, epoch_unwind('nested_1', false);
COMMIT;
SELECT active, epoch_unwind('nested_1', false) FROM epoch_stats();
SQL
) || bail "nested registrations"
mapfile -t rows <<<"$out"
check "same-file nesting uses the outer registration at capacity" test "${rows[0]}|${rows[1]}|${rows[2]}" = 't|1024|8|0'
check "the outer epoch still protects the retired root after a nested read" test "${rows[3]}" = t
check "a ninth file has no matching reader at capacity" test "${rows[4]}|${rows[5]}|${rows[6]}" = '8|0|8|t|8|0'
check "a replacement has its own floor" test "${rows[7]}|${rows[8]}" = 't|t|t'
check "rollback restores the original file's protection until commit" test "${rows[9]}|${rows[10]}" = 't|f|0|t'
finish
