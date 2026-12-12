#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 13
node_init hf 1 "shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.async_maintenance = off
autovacuum = off"
node_start hf || bail "start failed"
sql hf "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pg_walinspect" \
	"CREATE TABLE t (id int, payload text)" \
	"CREATE INDEX t_col ON t USING sift_col (id, payload) WITH (key_order = 'id')" \
	"INSERT INTO t SELECT i, md5(i::text) FROM generate_series(1, 200) i" \
	"CREATE FUNCTION budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" >/dev/null || bail "setup failed"
check "the slab has one hot partition" test "$(sql hf "SELECT sift._test_f2_l0_hot_promote('t_col', true)")" = t
before=$(sql hf "SELECT manifest_version FROM sift._test_f2_meta('t_col')")
work=$(dir hf)
gate=9100
tap_tx_hold hf prepare "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_HOT_FLUSH_PREPARE))))"
PGAPPNAME=budgeted_flusher sql hf "SET sift.test_phase_gate = $gate" \
	"SELECT busy, step_bytes, wal_bytes FROM budgeted_step('t_col', 1, 1 << 20)" >"$work/flush.out" 2>&1 &
flusher=$!
waiting() { [[ $(sql hf "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE application_name = 'budgeted_flusher'
	AND wait_event_type = 'Lock' AND wait_event = 'advisory')") == t ]]; }
wait_for waiting 10 || bail "the flusher did not reach the preparation gate"
(sql hf "INSERT INTO t VALUES (201, md5('201'))" >"$work/writer.out" 2>&1; echo $? >"$work/writer.rc") &
writer=$!
writer_done() { [[ -f $work/writer.rc && $(cat "$work/writer.rc") == 0 ]]; }
check "the writer finishes while the flusher holds its candidate slab snapshot" wait_for writer_done 10
lsn=$(sql hf "SELECT pg_current_wal_insert_lsn()")
tap_tx_release prepare
wait "$writer"
wait "$flusher" || bail "the flusher failed: $(cat "$work/flush.out")"
check "the changed snapshot reports busy without charging a write or WAL" test "$(cat "$work/flush.out")" = 't|1048576|0'
check "deferral preserves the manifest version and keeps the hot slab" test "$(sql hf \
	"SELECT manifest_version = $before FROM sift._test_f2_meta('t_col')" \
	"SELECT count(*) = 1 AND bool_and(has_slab) FROM sift._test_f2_partitions('t_col')")" = $'t\nt'
check "the deferred flusher logs no slab or metadata pages" test "$(sql hf \
	"SELECT CASE WHEN '$lsn'::pg_lsn >= pg_current_wal_flush_lsn() THEN true ELSE
	 NOT EXISTS (SELECT FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn(), false)
	 WHERE relfilenode = pg_relation_filenode('t_col')) END")" = t
check "a new step writes all rows once and passes the integrity check" test "$(sql hf \
	"SELECT NOT more AND NOT busy FROM budgeted_step('t_col', 1, 1 << 20)" \
	"SELECT NOT bool_or(has_slab) AND sum(total_rows) = 201 AND NOT EXISTS (SELECT FROM sift.check('t_col', true))
	 FROM sift._test_f2_partitions('t_col')")" = $'t\nt'

sql hf "CREATE TABLE t_nodsm (id int, payload text)" \
	"CREATE INDEX t_nodsm_col ON t_nodsm USING sift_col (id, payload) WITH (key_order = 'id')" \
	"INSERT INTO t_nodsm SELECT i, md5(i::text) FROM generate_series(1, 200) i" \
	"CREATE TABLE t_dsm (id int, payload text)" \
	"CREATE INDEX t_dsm_col ON t_dsm USING sift_col (id, payload) WITH (key_order = 'id')" \
	"INSERT INTO t_dsm SELECT i, md5(i::text) FROM generate_series(1, 200) i" >/dev/null || bail "dsm setup failed"
check "the dsm-miss slabs have one hot partition each" test "$(sql hf \
	"SELECT sift._test_f2_l0_hot_promote('t_nodsm_col', true) AND sift._test_f2_l0_hot_promote('t_dsm_col', true)")" = t
sql hf "SET enable_indexscan = off; SET enable_bitmapscan = off" \
	"SELECT count(*) FROM t_nodsm" "SELECT count(*) FROM t_dsm" >/dev/null || bail "set heap visibility hints failed"
node_stop hf
node_start hf || bail "restart failed"
check "a quiet budgeted flush under DSM miss writes all rows cleanly" test "$(sql hf \
	"SET sift.test_dsm_fail = 'sift_l0_gc'" \
	"SELECT NOT more AND NOT busy FROM budgeted_step('t_nodsm_col', 1, 1 << 20)" \
	"SELECT NOT bool_or(has_slab) AND sum(total_rows) = 200 AND NOT EXISTS (SELECT FROM sift.check('t_nodsm_col', true))
	 FROM sift._test_f2_partitions('t_nodsm_col')")" = $'t\nt'
before=$(sql hf "SELECT manifest_version FROM sift._test_f2_meta('t_dsm_col')")
tap_tx_hold hf prepare "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_HOT_FLUSH_PREPARE))))"
PGAPPNAME=budgeted_flusher sql hf "SET sift.test_dsm_fail = 'sift_l0_gc'" "SET sift.test_phase_gate = $gate" \
	"SELECT busy, step_bytes, wal_bytes FROM budgeted_step('t_dsm_col', 1, 1 << 20)" >"$work/dsm_flush.out" 2>&1 &
flusher=$!
wait_for waiting 10 || bail "the dsm-miss flusher did not reach the preparation gate"
(sql hf "INSERT INTO t_dsm VALUES (201, md5('201'))" >"$work/dsm_writer.out" 2>&1; echo $? >"$work/dsm_writer.rc") &
writer=$!
dsm_writer_done() { [[ -f $work/dsm_writer.rc && $(cat "$work/dsm_writer.rc") == 0 ]]; }
check "the writer attaches DSM and finishes while the dsm-miss flusher holds its snapshot" wait_for dsm_writer_done 10
lsn=$(sql hf "SELECT pg_current_wal_insert_lsn()")
tap_tx_release prepare
wait "$writer"
wait "$flusher" || bail "the dsm-miss flusher failed: $(cat "$work/dsm_flush.out")"
check "the dsm-miss changed snapshot reports busy without charging a write or WAL" test "$(cat "$work/dsm_flush.out")" = 't|1048576|0'
check "dsm-miss deferral preserves the manifest version and keeps the hot slab" test "$(sql hf \
	"SELECT manifest_version = $before FROM sift._test_f2_meta('t_dsm_col')" \
	"SELECT count(*) = 1 AND bool_and(has_slab) FROM sift._test_f2_partitions('t_dsm_col')")" = $'t\nt'
check "the deferred dsm-miss flusher logs no slab or metadata pages" test "$(sql hf \
	"SELECT CASE WHEN '$lsn'::pg_lsn >= pg_current_wal_flush_lsn() THEN true ELSE
	 NOT EXISTS (SELECT FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn(), false)
	 WHERE relfilenode = pg_relation_filenode('t_dsm_col')) END")" = t
check "a new step after dsm-miss deferral writes all rows once and passes the integrity check" test "$(sql hf \
	"SELECT NOT more AND NOT busy FROM budgeted_step('t_dsm_col', 1, 1 << 20)" \
	"SELECT NOT bool_or(has_slab) AND sum(total_rows) = 201 AND NOT EXISTS (SELECT FROM sift.check('t_dsm_col', true))
	 FROM sift._test_f2_partitions('t_dsm_col')")" = $'t\nt'
finish
