-- Parallel Sift Hybrid Aggregate (BM25 + f2 OLAP) over both sift_col (heap + BM25 + sift_col)
-- and sift_table (USING sift_table + BM25): verifies Gather workers launch, Parallel Aware hybrid
-- aggregate on selective and broad BM25 terms, NULL keys/measures, live unpromoted L0 + BM25
-- write-buffer rows, and 0-diff parity against stock PostgreSQL SeqScan.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET jit = off;

CREATE TABLE docs (
	id int NOT NULL,
	entity_id int NOT NULL,
	dim_id int,
	body text NOT NULL,
	metric int
) WITH (autovacuum_enabled = false);

CREATE TABLE docs_tbl (
	id int NOT NULL,
	entity_id int NOT NULL,
	dim_id int,
	body text NOT NULL,
	metric int
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO docs
SELECT
	g,
	(g - 1) / 25 + 1,
	CASE WHEN g % 17 = 0 THEN NULL ELSE g % 23 END,
	concat_ws(' ',
		CASE WHEN g % 2 = 0 THEN 'common' END,
		CASE WHEN g % 19 = 0 THEN 'alpha' END,
		CASE WHEN g % 47 = 0 THEN 'beta' END,
		'doc' || (g % 31),
		repeat('pad', 6)),
	CASE WHEN g % 13 = 0 THEN NULL ELSE ((g * 37) % 1000) - 200 END
FROM generate_series(1, 36000) g;

INSERT INTO docs_tbl SELECT * FROM docs;

CREATE INDEX docs_bm25 ON docs USING sift (body);
CREATE INDEX docs_col ON docs USING sift_col (id, entity_id, dim_id, metric) WITH (key_order = 'entity_id, id');
CREATE INDEX docs_tbl_bm25 ON docs_tbl USING sift (body);

VACUUM (FREEZE, ANALYZE) docs, docs_tbl;

-- Append live unpromoted L0 delta + BM25 write-buffer rows (plus UPDATE/DELETE) without VACUUM/maintain.
INSERT INTO docs
SELECT
	36000 + g,
	(g - 1) / 10 + 2000,
	CASE WHEN g % 11 = 0 THEN NULL ELSE g % 23 END,
	concat_ws(' ',
		'common',
		CASE WHEN g % 5 = 0 THEN 'alpha' END,
		'delta' || (g % 7)),
	CASE WHEN g % 7 = 0 THEN NULL ELSE (g * 19) % 500 END
FROM generate_series(1, 600) g;

INSERT INTO docs_tbl SELECT * FROM docs WHERE id > 36000;

UPDATE docs SET metric = metric + 100 WHERE id BETWEEN 100 AND 250;
UPDATE docs_tbl SET metric = metric + 100 WHERE id BETWEEN 100 AND 250;
DELETE FROM docs WHERE id % 997 = 0;
DELETE FROM docs_tbl WHERE id % 997 = 0;

CREATE FUNCTION pg_temp.check_par_hybrid(q text,
	OUT has_gather bool, OUT workers_launched bool, OUT is_hybrid_agg bool, OUT parallel_aware bool, OUT diff_rows bigint, OUT md5_match bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	rows_a text[];
	rows_b text[];
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL min_parallel_index_scan_size = 0;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	has_gather := jsonb_path_exists(j, 'lax $.** ? (@."Node Type" == "Gather")');
	workers_launched := jsonb_path_exists(j, 'lax $.** ? (@."Node Type" == "Gather" && @."Workers Launched" >= 1)');
	SELECT x INTO n FROM jsonb_path_query(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Hybrid Aggregate")') x LIMIT 1;
	is_hybrid_agg := n IS NOT NULL;
	parallel_aware := n IS NOT NULL AND coalesce((n->>'Parallel Aware')::bool, false);

	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO rows_a;

	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'SELECT coalesce(array_agg(r::text ORDER BY r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO rows_b;

	SELECT count(*) INTO diff_rows FROM (
		(SELECT unnest(rows_a) EXCEPT ALL SELECT unnest(rows_b))
		UNION ALL
		(SELECT unnest(rows_b) EXCEPT ALL SELECT unnest(rows_a))
	) d;
	md5_match := md5(array_to_string(rows_a, '|')) = md5(array_to_string(rows_b, '|'));
	SET LOCAL sift.enable_agg = on;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL enable_indexonlyscan = on;
END $$;

-- 1. Committed + unpromoted L0/write-buffer rows across selective & broad BM25 terms on sift_col and sift_table.
SELECT t.label, r.*
FROM (VALUES
	('col_selective', 'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE body @@> ''alpha'' GROUP BY dim_id'),
	('col_broad',     'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE body @@> ''common'' GROUP BY dim_id'),
	('col_filtered',  'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE entity_id BETWEEN 100 AND 1200 AND body @@> ''common'' GROUP BY dim_id'),
	('col_plain',     'SELECT count(*), sum(metric), avg(metric) FROM docs WHERE body @@> ''alpha'''),
	('tbl_selective', 'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> ''alpha'' GROUP BY dim_id'),
	('tbl_broad',     'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> ''common'' GROUP BY dim_id'),
	('tbl_filtered',  'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE entity_id BETWEEN 100 AND 1200 AND body @@> ''common'' GROUP BY dim_id'),
	('tbl_plain',     'SELECT count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> ''alpha''')
) AS t(label, q),
LATERAL pg_temp.check_par_hybrid(t.q) AS r
ORDER BY t.label;

-- 2. Cross-storage parity between docs (sift_col) and docs_tbl (sift_table) under parallel Sift Hybrid Aggregate.
BEGIN;
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL min_parallel_index_scan_size = 0;
SELECT count(*) = 0 AS col_vs_tbl_broad_parity FROM (
	(SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE body @@> 'common' GROUP BY dim_id
	 EXCEPT ALL
	 SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> 'common' GROUP BY dim_id)
	UNION ALL
	(SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> 'common' GROUP BY dim_id
	 EXCEPT ALL
	 SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE body @@> 'common' GROUP BY dim_id)
) d;
COMMIT;

-- 3. Uncommitted transaction write-buffer + L0 visibility parity (serial fallback inside write xact, then committed parallel).
BEGIN;
INSERT INTO docs VALUES
	(99001, 2500, NULL, 'alpha common live_tx_doc', 777),
	(99002, 2500, 3, 'alpha common live_tx_doc', NULL);
INSERT INTO docs_tbl VALUES
	(99001, 2500, NULL, 'alpha common live_tx_doc', 777),
	(99002, 2500, 3, 'alpha common live_tx_doc', NULL);
DELETE FROM docs WHERE id = 19;
DELETE FROM docs_tbl WHERE id = 19;
COMMIT;

SELECT t.label, r.*
FROM (VALUES
	('col_after_tx', 'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs WHERE body @@> ''alpha'' GROUP BY dim_id'),
	('tbl_after_tx', 'SELECT dim_id, count(*), sum(metric), avg(metric) FROM docs_tbl WHERE body @@> ''alpha'' GROUP BY dim_id')
) AS t(label, q),
LATERAL pg_temp.check_par_hybrid(t.q) AS r
ORDER BY t.label;

-- 4. A function that runs only in the leader (PARALLEL RESTRICTED) in a condition of the scan or in a FILTER keeps the hybrid aggregate in one process (the constant runs in the workers),
-- with the heap's answers.
CREATE FUNCTION leader_int(v int) RETURNS int LANGUAGE plpgsql STABLE PARALLEL RESTRICTED AS $$ BEGIN RETURN v; END $$;
SELECT t.label, r.*
FROM (VALUES
	('col_leader_key',    'SELECT dim_id, count(*), sum(metric) FROM docs WHERE body @@> ''common'' AND metric < leader_int(300) GROUP BY dim_id'),
	('col_constant_key',  'SELECT dim_id, count(*), sum(metric) FROM docs WHERE body @@> ''common'' AND metric < 300 GROUP BY dim_id'),
	('col_leader_filter', 'SELECT dim_id, count(*) FILTER (WHERE metric < leader_int(300)), sum(metric) FROM docs WHERE body @@> ''common'' GROUP BY dim_id')
) AS t(label, q),
LATERAL pg_temp.check_par_hybrid(t.q) AS r
ORDER BY t.label;

DROP FUNCTION leader_int(int);
DROP TABLE docs, docs_tbl;
RESET jit;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
