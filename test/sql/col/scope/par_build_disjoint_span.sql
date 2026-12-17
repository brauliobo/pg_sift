-- Parallel sift_scope build under tight maintenance_work_mem (col/f2/scope/build_par.c):
-- prefers bounded disjoint-span scheduling with run cutting/merging instead of key-sharded
-- full-index scan amplification, preserving exact EXCEPT ALL parity and bounded physical granule visits.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	grp int NOT NULL,
	PRIMARY KEY (entity_id, grp)
) WITH (autovacuum_enabled = false);
-- 600 distinct scope keys so key_budget(all_keys) exceeds a single participant's share under tight maintenance_work_mem.
INSERT INTO dim_pairs
SELECT e, 1 + (e * 31 + j * 13) % 600
FROM generate_series(1, 2400) e, generate_series(0, 1) j
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	day date NOT NULL,
	tag text NOT NULL,
	v int NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);
-- 16 full granules (16 * 8192 = 131072 rows) across 365 days and 4 tags.
INSERT INTO facts
SELECT i,
	   1 + ((i::int8 * 7919) % 2400)::int,
	   date '2024-01-01' + (i * 17) % 365,
	   't' || (i % 4),
	   i % 97
-- 131072 rows produce >= 16 granules so parallel disjoint-span scheduling assigns multiple disjoint spans across workers
FROM generate_series(1, 131072) i;

VACUUM (FREEZE, ANALYZE) facts, dim_pairs;

SET maintenance_work_mem = '64MB';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, day, tag, v)
WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');

SELECT sum(granules)::bigint AS total_granules FROM sift.parts('facts_base') \gset
SELECT :total_granules BETWEEN 16 AND 32 AS has_16_to_32_granules;

-- Build sift_scope in parallel under tight maintenance_work_mem where full key state exceeds a participant share.
SET maintenance_work_mem = '6MB';
SET max_parallel_maintenance_workers = 2;
SET sift.test_limits = 'scope_build_mem_min=65536,scope_pool_inline=12288';
SET sift.test_par_workers = 0;
SELECT FROM sift._test_f2_scope_build_stats(true);

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, day)
WITH (base = 'facts_base', pairs = 'dim_pairs(entity_id, grp) using dim_pairs_pkey',
	  dims = 'tag', measures = 'v', refresh = 'manual');

SELECT current_setting('sift.test_par_workers')::int >= 2 AS used_parallel_workers,
	   last_mode = 'parallel' AS parallel_mode,
	   physical_granule_visits = :total_granules AS exact_single_pass_visits,
	   physical_granule_visits <= :total_granules AS bounded_visits
FROM sift._test_f2_scope_build_stats(true);

SELECT count(*) AS tmp_leftovers FROM pg_ls_tmpdir();
SELECT count(*) AS check_problems FROM sift.check('facts_scope', true);

-- Exact EXCEPT ALL parity against plain SeqScan across group, filtered, month, and dimension queries.
CREATE FUNCTION pg_temp.check_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	d1 bigint;
	d2 bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'CREATE TEMP TABLE _heap_res ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO d1 FROM (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _heap_res) a;
	SELECT count(*) INTO d2 FROM (SELECT * FROM _heap_res EXCEPT ALL SELECT * FROM _sift_res) b;
	DROP TABLE _sift_res, _heap_res;
	RETURN d1 = 0 AND d2 = 0;
END $$;

SELECT pg_temp.check_parity(
	'SELECT p.grp, count(*) AS c, sum(f.v) AS s FROM facts f JOIN dim_pairs p USING (entity_id) GROUP BY p.grp'
) AS parity_all_groups,
pg_temp.check_parity(
	'SELECT p.grp, f.tag, count(*) AS c, sum(f.v) AS s FROM facts f JOIN dim_pairs p USING (entity_id) WHERE p.grp IN (1, 17, 42, 599) GROUP BY 1, 2'
) AS parity_group_dim,
pg_temp.check_parity(
	'SELECT p.grp, date_trunc(''month'', f.day) AS m, count(*) AS c, sum(f.v) AS s FROM facts f JOIN dim_pairs p USING (entity_id) WHERE p.grp IN (1, 17, 42) GROUP BY 1, 2'
) AS parity_group_month,
pg_temp.check_parity(
	'SELECT count(*) AS c, sum(f.v) AS s FROM facts f JOIN dim_pairs p USING (entity_id) WHERE p.grp = 17 AND f.day BETWEEN date ''2024-03-01'' AND date ''2024-06-15'''
) AS parity_day_window;

DROP TABLE facts, dim_pairs;
RESET sift.test_limits;
RESET sift.test_par_workers;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET min_parallel_table_scan_size;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET jit;
RESET TimeZone;
RESET client_min_messages;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
