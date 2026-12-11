-- The maint_due of sift.status: a pending-delete chain shorter than a fold (SIFT_PEND_DEL_FOLD_PAGES) does not hide a backlog of level-0 parts to compact; alone, it is still named.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE d (v int);
CREATE INDEX d_idx ON d USING sift_col (v);
SELECT count(sift._test_f2_add_part('d_idx', 1, NULL, 100, i * 1000, i * 1000 + 1)) AS l0_parts FROM generate_series(0, 7) i;
SELECT maint_due, l0_parts FROM sift.status('d_idx');
SELECT sift._test_f2_delete('d_idx', 1, NULL, 1, 5, 3, 1);
SELECT sift._test_f2_pending('d_idx', 1, NULL);
SELECT maint_due, l0_parts FROM sift.status('d_idx');

CREATE TABLE e (v int);
CREATE INDEX e_idx ON e USING sift_col (v);
SELECT sift._test_f2_add_part('e_idx', 1, NULL, 100, 0, 1) > 0 AS added;
SELECT sift._test_f2_delete('e_idx', 1, NULL, 1, 5, 3, 1);
SELECT sift._test_f2_pending('e_idx', 1, NULL);
SELECT maint_due, l0_parts FROM sift.status('e_idx');

DROP TABLE d, e;

SET sift.test_limits = 'f2_granule_rows=64,compact_l0_max=12';
SET maintenance_work_mem = '4MB';
SET max_parallel_workers_per_gather = 0;
\pset format unaligned

CREATE FUNCTION pg_temp.claim_parity(tbl regclass, idx text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT k, v FROM %s WHERE k >= 0', tbl);
	plan jsonb;
	same boolean;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
	EXECUTE 'CREATE TEMP TABLE claim_indexed ON COMMIT DROP AS ' || q;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE claim_heap ON COMMIT DROP AS ' || q;
	SELECT NOT EXISTS (
		(TABLE claim_heap EXCEPT ALL TABLE claim_indexed)
		UNION ALL
		(TABLE claim_indexed EXCEPT ALL TABLE claim_heap)
	) INTO same;
	RETURN (plan::text LIKE '%' || idx || '%' OR plan::text LIKE '%Sift Projection Scan%') AND same;
END $$;

CREATE TEMP TABLE claim_metrics (n int, kind text, stats int8[]);
\set ECHO none
SELECT cmd FROM (VALUES (8), (48)) sizes(n)
CROSS JOIN LATERAL unnest(string_to_array(format($fixture$
	CREATE TABLE work_%1$s (k int8, v int4);
	CREATE INDEX work_%1$s_idx ON work_%1$s USING sift_col(k, v) WITH (key_order = 'k');
	SELECT sift._test_f2_split_many('work_%1$s_idx', 1, NULL, %1$s - 1, 256);
	INSERT INTO work_%1$s SELECT g, g %% 11 FROM generate_series(0, 256 * %1$s - 1) g WHERE g %% 256 < 128;
	SELECT count(*) FILTER (WHERE sift._test_f2_slab_flush('work_%1$s_idx', part_id, key_lo)) AS first_flushes
	FROM sift._test_f2_partitions('work_%1$s_idx');
	INSERT INTO work_%1$s SELECT g, g %% 11 FROM generate_series(0, 256 * %1$s - 1) g WHERE g %% 256 >= 128;
	SELECT count(*) FILTER (WHERE sift._test_f2_slab_flush('work_%1$s_idx', part_id, key_lo)) AS second_flushes
	FROM sift._test_f2_partitions('work_%1$s_idx') WHERE part_id <> %1$s;
	SELECT has_slab AS slab_before FROM sift._test_f2_partitions('work_%1$s_idx') WHERE part_id = %1$s;
	INSERT INTO claim_metrics VALUES (%1$s, 'slab', sift._test_f2_claim_route('work_%1$s_idx', 1, %1$s, (%1$s - 1) * 256));
	SELECT count(*) AS full_partitions, bool_and(l0_parts = 2 AND NOT has_slab) AS slabs_flushed
	FROM sift._test_f2_partitions('work_%1$s_idx') WHERE total_rows = 256;
	DELETE FROM work_%1$s WHERE k = (%1$s - 1) * 256 + 4;
	SELECT sift._test_f2_pending('work_%1$s_idx', %1$s, (%1$s - 1) * 256) <> 'recs=0 pages=0' AS pending_before;
	INSERT INTO claim_metrics VALUES (%1$s, 'fold', sift._test_f2_claim_route('work_%1$s_idx', 2, %1$s, (%1$s - 1) * 256));
	SELECT sift._test_f2_pending('work_%1$s_idx', %1$s, (%1$s - 1) * 256) AS pending_after;
	INSERT INTO claim_metrics VALUES (%1$s, 'compact', sift._test_f2_claim_route('work_%1$s_idx', 3, %1$s, (%1$s - 1) * 256));
	SELECT bool_and(l0_parts = CASE WHEN part_id = %1$s THEN 0 ELSE 2 END) AS only_target_compacted
	FROM sift._test_f2_partitions('work_%1$s_idx');
	SELECT pg_temp.claim_parity('work_%1$s', 'work_%1$s_idx') AS same_rows;
	DROP TABLE work_%1$s;
$fixture$, n), ';')) WITH ORDINALITY AS steps(cmd, ord)
WHERE btrim(cmd) <> '' ORDER BY n, ord \gexec
\set ECHO all

-- A page of inline entries is one visit. The counters cover the initial claim routing and all full directory reads during the step.
SELECT kind, a.stats[2] AS full_reads_8, b.stats[2] AS full_reads_48, a.stats[3] AS route_pages_8, b.stats[3] AS route_pages_48,
	a.stats[1] = 0 AND b.stats[1] = 0 AS done,
	a.stats[2] = 0 AND b.stats[2] = 0 AND b.stats[3] <= a.stats[3] + 1 AS bounded
FROM claim_metrics a JOIN claim_metrics b USING (kind)
WHERE a.n = 8 AND b.n = 48 ORDER BY kind;
DROP TABLE claim_metrics;
DROP EXTENSION pg_sift_test, pg_sift;
