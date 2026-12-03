-- Wave 1.5 diagnostics and memory/prefetch checks:
--   1. HT presize cap (16384) + lazy ext_slab + distinct memory in sift_agg_group_bytes()
--   2. 6-key compact group (CMP_MAX_KW 4 -> 8) parity and NULL handling
--   3. col_segments.format = 2 on Format 2.0 indexes
--   4. Format 2.0 sift.col_clustering metrics
--   5. SEC_PREAGG checked before prefetching SEC_GRANULES, AIO stats, and log-vs-heap vetted stats in EXPLAIN
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;

CREATE FUNCTION explain_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	RETURN (j::jsonb) -> 0 -> 'Plan' -> 'Sift';
END $$;

CREATE FUNCTION explain_has(q text, pat text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ pat THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

-- 1. HT presize cap + lazy ext_slab + distinct memory accounting
CREATE TABLE ht_diag (
	id int,
	f1 int,
	f2 int,
	v1 int8,
	v2 int8,
	d_int int,
	d_str text
) WITH (autovacuum_enabled = false);
INSERT INTO ht_diag
SELECT i,
       i % 2,
       CASE WHEN i <= 40 AND i % 2 = 0 THEN 0 ELSE 1 - (i % 2) END,
       i % 100,
       (i * 7) % 100,
       i % 4000,
       's_' || (i % 4000)
FROM generate_series(1, 140000) i; -- why: groups_est ~35k exceeds the 16384 presize cap
CREATE INDEX ht_diag_col ON ht_diag USING sift_col (id, f1, f2, v1, v2, d_int, d_str) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) ht_diag;

-- High groups_est (f1 = 0 AND f2 = 0 estimates ~35k groups, actual = 20 groups) with stddev (no compact, non-inline ext_slab).
-- With presize cap 16384 and lazy ext_slab under generous work_mem, Peak Memory stays ~2.1 MB (< 2.5 MB) instead of ~8+ MB.
BEGIN;
SET LOCAL work_mem = '32MB';
SELECT (s -> 'I/O and Memory' ->> 'Peak Memory')::bigint < 2621440 AS bounded_presize
FROM explain_json('SELECT id, count(*), sum(v1), stddev_samp(v2) FROM ht_diag WHERE f1 = 0 AND f2 = 0 GROUP BY id') AS s;
COMMIT;

-- Distinct memory is accounted in sift_agg_group_bytes() (4 groups, 4000 distinct ints + 4000 distinct strings).
SELECT (s -> 'I/O and Memory' ->> 'Peak Memory')::bigint > 65536 AS distinct_mem_accounted
FROM explain_json('SELECT f1, count(DISTINCT d_int), count(DISTINCT d_str) FROM ht_diag GROUP BY f1') AS s;

-- 2. 6-key compact group (5 int keys + 1 text key = 6 keys <= CMP_MAX_KW 8)
CREATE TABLE cmp6 (
	k1 int2,
	k2 int,
	k3 int,
	k4 int,
	k5 int8,
	t text,
	v int8
) WITH (autovacuum_enabled = false);
INSERT INTO cmp6
SELECT CASE WHEN i % 19 = 0 THEN NULL ELSE (i % 3)::int2 END,
       i % 5,
       i % 4,
       i % 3,
       (i % 7)::int8,
       CASE WHEN i % 23 = 0 THEN NULL ELSE 'k_' || (i % 6) END,
       i % 97
FROM generate_series(1, 10000) i;
CREATE INDEX cmp6_col ON cmp6 USING sift_col (k1, k2, k3, k4, k5, t, v);
VACUUM (FREEZE, ANALYZE) cmp6;

CREATE FUNCTION cmp6_parity(OUT nrows int, OUT diff_cnt bigint) LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.enable_agg = on;
	CREATE TEMP TABLE a6 ON COMMIT DROP AS
		SELECT k1, k2, k3, k4, k5, t, count(*) AS c, sum(v) AS s, min(v) AS mn, max(v) AS mx
		FROM cmp6 GROUP BY k1, k2, k3, k4, k5, t;
	SET LOCAL sift.enable_agg = off;
	CREATE TEMP TABLE b6 ON COMMIT DROP AS
		SELECT k1, k2, k3, k4, k5, t, count(*) AS c, sum(v) AS s, min(v) AS mn, max(v) AS mx
		FROM cmp6 GROUP BY k1, k2, k3, k4, k5, t;
	SELECT count(*) INTO nrows FROM a6;
	SELECT count(*) INTO diff_cnt FROM ((SELECT * FROM a6 EXCEPT ALL SELECT * FROM b6) UNION ALL (SELECT * FROM b6 EXCEPT ALL SELECT * FROM a6)) d;
END $$;
BEGIN;
SELECT nrows > 100 AS has_groups, diff_cnt = 0 AS exact_parity FROM cmp6_parity();
COMMIT;

-- 3 & 4. col_segments.format = 2 and F2 sift.col_clustering
CREATE TABLE f2c (
	id int,
	grp int,
	blk int,
	rnd int,
	lbl text,
	pad text
) WITH (autovacuum_enabled = false);
INSERT INTO f2c
SELECT i,
       i % 5,
       (i / 4000) * 1000 + (i % 50),
       abs(hashint4(i)) % 100000,
       'tag_' || (i % 7),
       md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text) || md5((i + 3)::text) || md5((i + 4)::text) || md5((i + 5)::text)
FROM generate_series(1, 20000) i;
CREATE INDEX f2c_col ON f2c USING sift_col (id, grp, blk, rnd, lbl, pad) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) f2c;

SELECT DISTINCT format FROM sift.col_segments('f2c_col') WHERE kind = 'immutable';

SELECT leaf, path, units > 1 AS multi_unit, zoned_units = units AS all_zoned, verdict
FROM sift.col_clustering('f2c_col')
ORDER BY leaf;

CREATE TABLE f2_empty (id int);
CREATE INDEX f2_empty_col ON f2_empty USING sift_col (id);
SELECT leaf, path, units, zoned_units, verdict FROM sift.col_clustering('f2_empty_col');

-- 5a. SEC_PREAGG checked before prefetching SEC_GRANULES, and AIO batch/block reporting
-- Preagg-answered query must not prefetch SEC_GRANULES
SELECT (s -> 'Granules' ->> 'Answered From Stored Aggregates')::bigint > 0 AS used_preagg,
       (s -> 'I/O and Memory' ->> 'Async Read Batches')::bigint = 0 AS no_prefetch_batches,
       (s -> 'I/O and Memory' ->> 'Async Read Blocks')::bigint = 0 AS no_prefetch_blocks
FROM explain_json('SELECT grp, count(*), sum(blk) FROM f2c GROUP BY grp') AS s;

-- A non-preagg scan of every column over multi-page windows prefetches whole granules through a ReadStream and reports AIO stats
SELECT (s -> 'I/O and Memory' ->> 'Async Read Batches')::bigint > 0 AS aio_batches_gt0,
       (s -> 'I/O and Memory' ->> 'Async Read Blocks')::bigint >= 16 AS aio_blocks_ge16
FROM explain_json($$SELECT blk % 3, count(*), sum(rnd), sum(id), sum(grp), max(lbl) FROM f2c WHERE pad LIKE '%a%' GROUP BY blk % 3$$) AS s;

-- A scan of a subset of columns prefetches only the projected column chunks (fewer blocks than all columns)
SELECT (s -> 'I/O and Memory' ->> 'Async Read Blocks')::bigint AS full_aio_blocks
FROM explain_json($$SELECT blk % 3, count(*), sum(rnd), sum(id), sum(grp), max(lbl) FROM f2c WHERE pad LIKE '%a%' GROUP BY blk % 3$$) AS s \gset
SELECT (s -> 'I/O and Memory' ->> 'Async Read Batches')::bigint > 0 AS proj_aio_batches_gt0,
       (s -> 'I/O and Memory' ->> 'Async Read Blocks')::bigint < :full_aio_blocks AS proj_aio_fewer_blocks
FROM explain_json($$SELECT blk % 3, count(*), sum(rnd) FROM f2c WHERE rnd >= 0 GROUP BY blk % 3$$) AS s;

-- 5b. Separate rows_log_vetted vs rows_heap_vetted in EXPLAIN
SET sift.test_create_format1 = on;
CREATE TABLE f1v (id int PRIMARY KEY, grp int, val int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO f1v SELECT i, i % 5, i % 100, 'init' FROM generate_series(1, 5000) i;
CREATE INDEX f1v_col ON f1v USING sift_col (id, grp, val) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) f1v;
-- HOT update clears VM bits on touched pages without writing new index entries; stamped segment vets via tombstone log
UPDATE f1v SET pad = 'hot' WHERE id % 10 = 0;

SELECT (s -> 'Scope Work' ->> 'Rows Checked Against Log')::bigint > 0 AS log_vet_gt0,
       (s -> 'Scope Work' ->> 'Rows Checked Against Heap')::bigint = 0 AS heap_vet_zero
FROM explain_json('SELECT grp, sum(val) FROM f1v GROUP BY grp') AS s;

SELECT explain_has('SELECT grp, sum(val) FROM f1v GROUP BY grp', 'rows checked against log') AS text_has_log_vet;

BEGIN;
SET LOCAL sift.test_no_heapfree = on;
SELECT (s -> 'Scope Work' ->> 'Rows Checked Against Log') IS NULL AS no_log_vet_when_disabled,
       (s -> 'Scope Work' ->> 'Rows Checked Against Heap')::bigint > 0 AS heap_vet_gt0
FROM explain_json('SELECT grp, sum(val) FROM f1v GROUP BY grp') AS s;
COMMIT;

DROP FUNCTION explain_json(text), explain_has(text, text), cmp6_parity();
DROP TABLE ht_diag, cmp6, f2c, f2_empty, f1v;
DROP EXTENSION pg_sift_test;
