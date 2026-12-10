#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 11
node_init fsm 1 "autovacuum = off
sift.async_maintenance = off
sift.shared_cache_kb = 0"
node_start fsm || bail "start failed"
out=$(sql fsm <<'SQL'
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE FUNCTION reclaim_batch(regclass) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_reclaim_batch' LANGUAGE C STRICT;
CREATE TABLE events (id integer);
CREATE INDEX events_idx ON events USING sift_store_test (id);
SELECT sift._test_f2_init('events_idx');
SELECT (sift._test_f2_alloc('events_idx', 16)).start AS first \gset
SELECT :first + 8 AS adjacent \gset
SELECT sift._test_f2_alloc('events_idx', 1);
CREATE TEMP TABLE holes AS
SELECT (sift._test_f2_alloc('events_idx', 8)).start AS blk, (sift._test_f2_alloc('events_idx', 1)).start AS guard
FROM generate_series(1, 520);
SELECT sift._test_f2_release('events_idx', :first, 8, 'none');
SELECT count(sift._test_f2_release('events_idx', blk, 8, 'none')) FROM holes;
SELECT sift._test_f2_reclaim('events_idx');
SELECT 'class3=' || (sift._test_f2_fsm('events_idx') LIKE '%c3=521 c4=0 %');
SELECT sift._test_f2_release('events_idx', :adjacent, 8, 'none');
SELECT (sift._test_f2_alloc('events_idx', 16)).start AS reused \gset
SELECT 'runs=' || :first || '/' || :adjacent || '/' || :reused;
SELECT 'adjacent=' || (:reused = :first);

CREATE INDEX blocked_idx ON events USING sift_store_test (id);
SELECT sift._test_f2_init('blocked_idx');
CREATE TEMP TABLE blocked AS
SELECT (sift._test_f2_alloc('blocked_idx', 1)).start AS blk FROM generate_series(1, 1020);
SELECT count(sift._test_f2_release('blocked_idx', blk, 1, 'future')) FROM blocked;
SELECT pg_current_wal_insert_lsn() AS before \gset
SELECT reclaim_batch('blocked_idx');
SELECT 'wal=' || (pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'before') = 0);
SELECT 'held=' || (sift._test_f2_check('blocked_idx') LIKE 'parts=0 quarantined=1020/1020 %');

CREATE INDEX small_idx ON events USING sift_store_test (id);
SELECT sift._test_f2_init('small_idx');
SELECT (sift._test_f2_alloc('small_idx', 16)).start AS first \gset
SELECT :first + 8 AS adjacent \gset
CREATE TEMP TABLE pinned AS
SELECT (sift._test_f2_alloc('small_idx', 1)).start AS blk FROM generate_series(1, 480);
SELECT sift._test_f2_release('small_idx', :first, 8, 'none');
SELECT sift._test_f2_reclaim('small_idx');
SELECT sift._test_f2_release('small_idx', :adjacent, 8, 'none');
SELECT count(sift._test_f2_release('small_idx', blk, 1, 'future')) FROM pinned;
SELECT reclaim_batch('small_idx');
SELECT 'small_setup=' || (sift._test_f2_fsm('small_idx') LIKE '%c3=2 c4=0 %');
SELECT EXISTS (SELECT FROM pg_available_extensions WHERE name = 'injection_points') AS inject \gset
\if :inject
CREATE EXTENSION injection_points;
SELECT injection_points_attach('sift-fsm-read-quarantine', 'error');
\endif
BEGIN;
SELECT pg_stat_get_xact_blocks_fetched('small_idx'::regclass) AS reads \gset
SELECT (sift._test_f2_alloc('small_idx', 16)).start AS reused \gset
SELECT 'reads=' || (pg_stat_get_xact_blocks_fetched('small_idx'::regclass) - :reads);
COMMIT;
\if :inject
SELECT injection_points_detach('sift-fsm-read-quarantine');
\endif
SELECT 'small_reused=' || (:first = :reused);
SELECT 'small_held=' || (sift._test_f2_check('small_idx') LIKE 'parts=0 quarantined=480/480 %');

CREATE INDEX mixed_idx ON events USING sift_store_test (id);
SELECT sift._test_f2_init('mixed_idx');
SELECT (sift._test_f2_alloc('mixed_idx', 2)).start AS first \gset
SELECT (sift._test_f2_alloc('mixed_idx', 2)).start AS second \gset
SELECT (sift._test_f2_alloc('mixed_idx', 4)).start AS third \gset
SELECT (sift._test_f2_alloc('mixed_idx', 8)).start AS fourth \gset
CREATE TEMP TABLE later AS
SELECT (sift._test_f2_alloc('mixed_idx', 1)).start AS blk FROM generate_series(1, 1020);
SELECT sift._test_f2_release('mixed_idx', blk, 2, 'now') FROM (VALUES (:first), (:second)) AS minima(blk);
SELECT sift._test_f2_release('mixed_idx', :third, 4, 'now');
SELECT sift._test_f2_release('mixed_idx', :fourth, 8, 'now');
SELECT count(sift._test_f2_release('mixed_idx', blk, 1, 'future')) FROM later;
SELECT 'before=' || (sift._test_f2_check('mixed_idx') LIKE 'parts=0 quarantined=1024/1036 %');
SELECT reclaim_batch('mixed_idx');
SELECT 'after=' || (sift._test_f2_check('mixed_idx') LIKE 'parts=0 quarantined=1020/1020 %' AND
                    sift._test_f2_fsm('mixed_idx') LIKE '%c1=2 c2=1 c3=1 %');

CREATE INDEX rotated_idx ON events USING sift_store_test (id);
SELECT sift._test_f2_init('rotated_idx');
CREATE TEMP TABLE rotated AS
SELECT i, (sift._test_f2_alloc('rotated_idx', 1)).start AS blk FROM generate_series(1, 510) i;
SELECT count(sift._test_f2_release('rotated_idx', blk, 1, 'none')) FROM rotated WHERE i <= 508;
SELECT sift._test_f2_release('rotated_idx', blk, 1, 'now') FROM rotated WHERE i = 509;
SELECT sift._test_f2_release('rotated_idx', blk, 1, 'future') FROM rotated WHERE i = 510;
SELECT reclaim_batch('rotated_idx');
SELECT 'rotated=' || (sift._test_f2_check('rotated_idx') LIKE 'parts=0 quarantined=1/1 %');
SQL
) || bail "allocator workload failed"
check "the large free list starts with 521 class-3 runs" grep -Fxq class3=true <<<"$out"
check "a class-4 allocation reuses adjacent class-3 runs" grep -Fxq adjacent=true <<<"$out"
check "the blocked quarantine writes zero WAL" grep -Fxq wal=true <<<"$out"
check "all equal-horizon extents remain in quarantine" grep -Fxq held=true <<<"$out"
check "the small free list starts with two class-3 runs" grep -Fxq small_setup=true <<<"$out"
check "the small-list allocation reuses the adjacent free runs" grep -Fxq small_reused=true <<<"$out"
reads=$(sed -n 's/^reads=//p' <<<"$out")
check "the small-list allocation fetches at most 32 buffers ($reads)" test "${reads:-33}" -le 32
check "the small-list allocation leaves the pinned quarantine intact" grep -Fxq small_held=true <<<"$out"
check "the queue counts both copies of the minimum before promotion" grep -Fxq before=true <<<"$out"
check "one batch promotes three successive minima and keeps the exact horizon of the remaining pages" grep -Fxq after=true <<<"$out"
check "reclaim keeps the exact quarantine horizon after advancing to a new head" grep -Fxq rotated=true <<<"$out"
finish
