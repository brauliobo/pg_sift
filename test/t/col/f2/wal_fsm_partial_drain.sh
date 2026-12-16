#!/usr/bin/env bash
# Partial structural FSM queue drain WAL reduction (logical head offset avoiding memmove/memset),
# on-demand compaction on append, and crash/restart parity (sift.check()).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
p=wfsm
node_init "$p" 1 "wal_level = replica
full_page_writes = on
wal_compression = off
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.format_version = '2.4'"
node_start "$p" || bail "start primary"

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
CREATE TABLE sample (id int, v int) WITH (fillfactor = 50);
INSERT INTO sample SELECT i, i FROM generate_series(1, 2048) i;
CREATE INDEX sample_col ON sample USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)');
SQL
sql "$p" "VACUUM (FREEZE, ANALYZE) sample" >/dev/null || bail "vacuum sample"

# Pin struct_epoch at SIFT_F2_GATE_KLL_VIEW so structural pages accumulate on one SIFT_FSM_CLASS_STRUCT_Q page.
gate=7910
lock=$((gate + $(phase SIFT_F2_GATE_KLL_VIEW)))
tap_tx_hold "$p" gate "SELECT pg_advisory_lock($lock)"
sql "$p" "SET sift.test_phase_gate = $gate" "SELECT sift.approx_percentile('sample', 'v', 1)" >/dev/null 2>&1 &
reader=$!
tap_tx_wait_blocked "$p" || bail "quantile reader did not reach its view"

# Repeated compactions retire structural pages into SIFT_FSM_CLASS_STRUCT_Q on a single queue page (cap ~507).
sql "$p" <<'SQL' >/dev/null || bail "retire compactions"
DO $$
BEGIN
	FOR i IN 1..350 LOOP
		PERFORM sift._test_f2_compact('sample_col', 1, NULL,
			ARRAY(SELECT part_gen FROM sift.parts('sample_col')));
	END LOOP;
END $$;
SQL

pend0=$(sql "$p" "SELECT struct_pending_blocks FROM sift.status('sample_col')")
check "accumulated >300 structural pending blocks ($pend0)" test "$pend0" -gt 300

# Release the reader pin so partial drains (64 entries per batch via sift_fsm_prepare_struct_release) can proceed.
tap_tx_release gate
wait "$reader" || bail "reader failed"

# Warm up one compaction so the queue page is past any post-checkpoint FPI and has non-zero logical head.
sql "$p" "SELECT sift._test_f2_compact('sample_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('sample_col')))" >/dev/null || bail "warmup drain"
pend1=$(sql "$p" "SELECT struct_pending_blocks FROM sift.status('sample_col')")
check "warmup partial drain left >200 entries on the queue page ($pend1)" test "$pend1" -lt "$pend0" -a "$pend1" -gt 200

lsn0=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
sql "$p" "SELECT sift._test_f2_compact('sample_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('sample_col')))" >/dev/null || bail "partial drain 1"
sql "$p" "SELECT sift._test_f2_compact('sample_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('sample_col')))" >/dev/null || bail "partial drain 2"
lsn1=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
# Flush WAL past lsn1 so pg_get_wal_records_info can read the XID-less compaction records.
sql "$p" "CREATE TEMP TABLE _wal_flush (x int)" >/dev/null || bail "flush wal"

pend2=$(sql "$p" "SELECT struct_pending_blocks FROM sift.status('sample_col')")
# Measure Generic WAL bytes for the two partial drains (excluding full-page images).
gen_wal=$(sql "$p" "
SELECT coalesce(sum(record_length - fpi_length), 0)::bigint
FROM pg_get_wal_records_info('$lsn0', '$lsn1')
WHERE resource_manager = 'Generic'")
max_gen_rec=$(sql "$p" "
SELECT coalesce(max(record_length - fpi_length), 0)::bigint
FROM pg_get_wal_records_info('$lsn0', '$lsn1')
WHERE resource_manager = 'Generic'")
total_wal=$(sql "$p" "SELECT pg_wal_lsn_diff('$lsn1'::pg_lsn, '$lsn0'::pg_lsn)::bigint")
diag "wal_fsm_partial_drain: pending $pend0 -> $pend1 -> $pend2, total_wal=$total_wal generic_non_fpi=$gen_wal max_generic_rec=$max_gen_rec"

check "two partial drains advanced queue ($pend1 -> $pend2)" test "$pend2" -lt "$pend1" -a "$pend2" -gt 100
# Without logical head, each partial drain shifts >3.5 KiB (max_generic_rec > 3500); with logical head, only header bytes change (< 1500).
check "partial drain Generic WAL avoids memmove shift (max_rec=$max_gen_rec < 1500, gen_wal=$gen_wal)" test "$max_gen_rec" -gt 0 -a "$max_gen_rec" -lt 1500

out=$(sql "$p" "SELECT problem FROM sift.check('sample_col', true)" 2>&1)
check "sift.check clean with non-zero logical head" test -z "$out"

# Crash while logical head > 0 and verify crash recovery + sift.check().
want=$(sql "$p" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SET sift.enable_agg = off" \
	"SELECT count(*), sum(v) FROM sample")
crash "$p"
node_start "$p" || bail "restart after crash"

out=$(sql "$p" "SELECT problem FROM sift.check('sample_col', true)" 2>&1)
check "sift.check clean after crash with non-zero logical head" test -z "$out"

got=$(sql "$p" "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM sample")
check "query parity after crash ($got)" test "$got" = "$want"

# Drain completely and verify structural queue empties cleanly.
sql "$p" "SELECT sift._test_f2_reclaim('sample_col')" >/dev/null || bail "full drain"
pend_end=$(sql "$p" "SELECT struct_pending_blocks FROM sift.status('sample_col')")
check "full drain empties structural queue ($pend_end)" test "$pend_end" = 0

out=$(sql "$p" "SELECT problem FROM sift.check('sample_col', true)" 2>&1)
check "sift.check clean after full drain" test -z "$out"

finish
