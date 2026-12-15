-- A participant of a parallel aggregate over a Format 1 sift_col index or sift_table reads every morsel it claims through one source (col/f1/store_ops_par.c): the groups of a
-- run of many morsels per participant, over dead rows, new versions, write-buffer rows, an aborted insert and a rescan of the Gather, are the groups of the plan without Sift.
SET client_min_messages = warning;
SET sift.test_create_format1 = on;

CREATE TABLE pm_c (id int, g int, v int8, pad text) WITH (autovacuum_enabled = false);
-- 300000 rows are some 37 superblocks: the guided claims of three participants end in runs of one, so each participant reads several morsels through its source
INSERT INTO pm_c SELECT i, i % 13, i % 1000, repeat('p', 40) FROM generate_series(1, 300000) i;
CREATE INDEX pm_c_col ON pm_c USING sift_col (id, g, v);
CREATE TABLE pm_t (id int, g int, v int8, pad text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO pm_t SELECT * FROM pm_c;
VACUUM ANALYZE pm_c;
VACUUM ANALYZE pm_t;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET parallel_leader_participation = on;
SET seq_page_cost = 10000;

-- the rows a query gives with the Sift aggregate, less those of the plan with no Sift aggregate or sift_col scan, and the other way round (0: the same multiset)
CREATE FUNCTION pm_diff(q text) RETURNS int8 LANGUAGE plpgsql AS $$
DECLARE d int8;
BEGIN
	EXECUTE 'CREATE TEMP TABLE pm_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true), set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE pm_off AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.enable_col_scan', 'on', true);
	SELECT count(*) INTO d FROM ((TABLE pm_on EXCEPT ALL TABLE pm_off) UNION ALL (TABLE pm_off EXCEPT ALL TABLE pm_on)) x;
	DROP TABLE pm_on;
	DROP TABLE pm_off;
	RETURN d;
END $$;

-- parallel: a Gather over the Sift aggregate; morsels: parallel work ran over many more granules than participants, so guided claims read several morsels per participant through its source
CREATE FUNCTION pm_shape(q text, OUT parallel bool, OUT morsels bool) LANGUAGE plpgsql AS $$
DECLARE j json; granules int8;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	parallel := j::text ~ '"Workers Launched": [12]' AND j::text ~ 'Sift (Aggregate|Two-Level Aggregate)';
	granules := coalesce((SELECT sum((m[1])::int8) FROM regexp_matches(j::text, '"(?:Scanned|Answered From Stored Aggregates)": ([0-9]+)', 'g') m), 0);
	morsels := j::text ~ '"Work Batches Stolen": [0-9]+' AND granules > 9;
END $$;

\set qc 'SELECT g, count(*) AS n, sum(v) AS s, min(id) AS lo, max(id) AS hi FROM pm_c GROUP BY g'
\set qt 'SELECT g, count(*) AS n, sum(v) AS s, min(id) AS lo, max(id) AS hi FROM pm_t GROUP BY g'
\set qcw 'SELECT g, count(*) AS n, sum(v) AS s FROM pm_c WHERE id > 1000 GROUP BY g'
\set qtw 'SELECT g, count(*) AS n, sum(v) AS s FROM pm_t WHERE id > 1000 GROUP BY g'

-- 1. Settled rows
SELECT * FROM pm_shape(:'qc');
SELECT * FROM pm_shape(:'qt');
SELECT pm_diff(:'qc') AS index_settled, pm_diff(:'qt') AS table_settled, pm_diff(:'qcw') AS index_qual, pm_diff(:'qtw') AS table_qual;

-- 2. Dead rows, new versions and write-buffer rows in every morsel, and an insert that rolled back
DELETE FROM pm_c WHERE id % 17 = 0;
UPDATE pm_c SET v = v + 7, g = (g + 1) % 13 WHERE id % 23 = 0;
INSERT INTO pm_c SELECT i, i % 13, i % 1000, 'w' FROM generate_series(300001, 310000) i;
DELETE FROM pm_t WHERE id % 17 = 0;
UPDATE pm_t SET v = v + 7, g = (g + 1) % 13 WHERE id % 23 = 0;
INSERT INTO pm_t SELECT i, i % 13, i % 1000, 'w' FROM generate_series(300001, 310000) i;
BEGIN;
INSERT INTO pm_c SELECT i, 0, 1, 'r' FROM generate_series(400001, 405000) i;
INSERT INTO pm_t SELECT i, 0, 1, 'r' FROM generate_series(400001, 405000) i;
ROLLBACK;
SELECT * FROM pm_shape(:'qc');
SELECT * FROM pm_shape(:'qt');
SELECT pm_diff(:'qc') AS index_written, pm_diff(:'qt') AS table_written, pm_diff(:'qcw') AS index_written_qual, pm_diff(:'qtw') AS table_written_qual;

-- 3. The rows of the snapshot of a transaction that deleted some itself
BEGIN;
DELETE FROM pm_c WHERE g = 3 AND id % 2 = 0;
DELETE FROM pm_t WHERE g = 3 AND id % 2 = 0;
SELECT pm_diff(:'qc') AS index_own_deletes, pm_diff(:'qt') AS table_own_deletes;
ROLLBACK;

-- 4. A rescan of the Gather: every probe of the outer side runs the parallel aggregate again
\set qr 'SELECT o.k, a.n, a.s FROM (VALUES (1), (5), (9)) o(k) CROSS JOIN LATERAL (SELECT count(*) AS n, sum(v) AS s FROM pm_c WHERE g = o.k) a'
\set qrt 'SELECT o.k, a.n, a.s FROM (VALUES (1), (5), (9)) o(k) CROSS JOIN LATERAL (SELECT count(*) AS n, sum(v) AS s FROM pm_t WHERE g = o.k) a'
SELECT pm_diff(:'qr') AS index_rescan, pm_diff(:'qrt') AS table_rescan;

-- 5. After VACUUM: the tombstones folded into the units
VACUUM pm_c;
VACUUM pm_t;
SELECT pm_diff(:'qc') AS index_vacuumed, pm_diff(:'qt') AS table_vacuumed;
SELECT * FROM pm_shape(:'qc');

DROP TABLE pm_c, pm_t;
DROP FUNCTION pm_diff(text), pm_shape(text);
