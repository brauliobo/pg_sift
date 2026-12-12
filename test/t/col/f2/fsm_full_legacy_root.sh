#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 14
node_init legacy 1 "autovacuum = off
sift.async_maintenance = off
sift.shared_cache_kb = 0"
node_start legacy || bail "start failed"
sql legacy <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE FUNCTION epoch_unwind(regclass, boolean) RETURNS boolean
AS '$libdir/pg_sift', 'sift_test_f2_epoch_unwind' LANGUAGE C STRICT;
CREATE FUNCTION full_legacy_root(regclass, boolean) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_legacy_root_full' LANGUAGE C STRICT;
CREATE FUNCTION full_v2_root(regclass, boolean) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_v2_root_full' LANGUAGE C STRICT;
CREATE FUNCTION struct_batch(regclass) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_struct_batch' LANGUAGE C STRICT;
CREATE TABLE events (id integer);
CREATE INDEX events_idx ON events USING sift_col (id);
SELECT full_legacy_root('events_idx', false);
CREATE INDEX events_v2 ON events USING sift_store_test (id);
SELECT sift._test_f2_init('events_v2');
SELECT full_v2_root('events_v2', false);
CREATE TABLE batch_events (id integer);
CREATE INDEX events_batch ON batch_events USING sift_col (id);
VACUUM batch_events;
SQL
stats() { sql legacy "SELECT sift._test_f2_check('events_idx')"; }
check "the full legacy root has all 200 slabs" grep -q 'meta_free=1598/1600' <<<"$(stats)"
check "the full root upgrades" test -z "$(sql legacy "SELECT full_legacy_root('events_idx', true)")"
check "the migration spends one metadata block and preserves all slab space" grep -q 'meta_free=1597/1600' <<<"$(stats)"
check "sift.check reads the migrated chain" test "$(sql legacy "SELECT count(*) FROM sift.check('events_idx', true)")" = 0
check "the upgraded allocator can allocate a page" test "$(sql legacy "SELECT sift._test_f2_meta_alloc('events_idx')")" -gt 1
check "the full v2 root has all 199 slabs" grep -q 'meta_free=1590/1592' <<<"$(sql legacy "SELECT sift._test_f2_check('events_v2')")"
check "the full v2 root migrates to the structural queue" test -z "$(sql legacy "SELECT full_v2_root('events_v2', true)")"
check "v3 keeps all slabs, including a chain page outside the slab's first block" \
	grep -q 'meta_free=1588/1592' <<<"$(sql legacy "SELECT sift._test_f2_check('events_v2')")"
sql legacy "SELECT struct_batch('events_batch')" >/dev/null || bail "publish a structural queue batch"
check "the full structural batch spans two queue pages" test "$(sql legacy "SELECT struct_pending_blocks FROM sift.status('events_batch')")" = 509
check "both pages of the pending batch pass ownership checks" test "$(sql legacy "SELECT count(*) FROM sift.check('events_batch', true)")" = 0
sql legacy "VACUUM batch_events" >/dev/null || bail "drain both queue pages"
check "the batch drains without touching live blocks" test "$(sql legacy "SELECT struct_pending_blocks FROM sift.status('events_batch')")" = 0
check "the allocator is consistent after the batch drains" test "$(sql legacy "SELECT count(*) FROM sift.check('events_batch', true)")" = 0
node_init noepoch 2 "autovacuum = off
sift.async_maintenance = off
sift.test_dsm_fail = 'sift_struct_epoch'"
node_start noepoch || bail "start without structural DSM"
sql noepoch <<'SQL' >/dev/null || bail "seed a wide manifest without structural DSM"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_walinspect;
CREATE FUNCTION wide_manifest(regclass, boolean) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_wide_manifest' LANGUAGE C STRICT;
CREATE TABLE wide_events (id integer);
CREATE INDEX events_wide ON wide_events USING sift_col (id);
SELECT wide_manifest('events_wide', true);
SELECT pg_current_xact_id();
SELECT sift._test_f2_reclaim('events_wide');
SQL
out=$(sql noepoch <<'SQL'
SELECT count(*) AS old_dirs FROM sift.col_extents('events_wide') WHERE what = 'partdir' \gset
SELECT pg_current_wal_insert_lsn() AS before \gset
SELECT wide_manifest('events_wide', false) \gset
WITH last_write AS (
  SELECT array_agg(relblocknumber) AS blocks
  FROM pg_get_wal_block_info(:'before', pg_current_wal_flush_lsn(), false)
  WHERE relfilenode = pg_relation_filenode('events_wide')
  GROUP BY start_lsn ORDER BY start_lsn DESC LIMIT 1
)
SELECT :old_dirs > 508 AND sp.pending_blocks = :old_dirs AND st.struct_pending_blocks = 0 AND blocks @> ARRAY[0, 1]::bigint[]
FROM sift.space('events_wide') sp, sift.status('events_wide') st, last_write;
SQL
)
check "DSM failure publishes the whole directory retirement in the manifest WAL record" test "$out" = t
cycle=("SELECT epoch_unwind('events_idx', true)" "SELECT epoch_unwind('events_idx', false)")
check "structural epoch unwind runs in successive transactions" \
	test "$(sql legacy "${cycle[@]}" "${cycle[@]}")" = $'t\nt\nt\nt'

finish
