#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init legacy 1 "autovacuum = off
sift.async_maintenance = off
sift.shared_cache_kb = 0"
node_start legacy || bail "start failed"
sql legacy <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE FUNCTION full_legacy_root(regclass, boolean) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_legacy_root_full' LANGUAGE C STRICT;
CREATE TABLE events (id integer);
CREATE INDEX events_idx ON events USING sift_col (id);
SELECT full_legacy_root('events_idx', false);
SQL
stats() { sql legacy "SELECT sift._test_f2_check('events_idx')"; }
check "the full legacy root has all 200 slabs" grep -q 'meta_free=1598/1600' <<<"$(stats)"
check "the full root upgrades" test -z "$(sql legacy "SELECT full_legacy_root('events_idx', true)")"
check "the migration spends one metadata block and preserves all slab space" grep -q 'meta_free=1597/1600' <<<"$(stats)"
check "sift.check reads the migrated chain" test "$(sql legacy "SELECT count(*) FROM sift.check('events_idx', true)")" = 0
check "the upgraded allocator can allocate a page" test "$(sql legacy "SELECT sift._test_f2_meta_alloc('events_idx')")" -gt 1
finish
