-- A Sift Aggregate over many partitions alike prices three of them for all, and gives the price every partition priced alone gives; a partition with no index of the others, or whose
-- index is quarantined, keeps every answer of the plan without the extension. A generic plan whose parameters keep no partition opens none and answers as SQL does over no row: one row of
-- an aggregate without groups, no row of one with them. = ANY of a parameter is priced for the share of partitions its elements keep.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
\ir test/common/sql/agg/base.sql

\ir test/common/sql/agg/same.sql

CREATE FUNCTION node_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ 'Sift Aggregate' THEN RETURN substring(l from 'cost=[0-9.]+\.\.([0-9.]+)')::float8; END IF;
	END LOOP;
	RETURN NULL;
END $$;
CREATE FUNCTION parts_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Partitions (Considered|Removed):|Sift Aggregate' THEN r := r || btrim(regexp_replace(l, '\(actual.*\)', '')) || ' '; END IF;
	END LOOP;
	RETURN btrim(r);
END $$;

-- 64 partitions alike: three priced for all give the price of the 64 priced one by one (the same cost as below the threshold, scaled by the partitions)
CREATE TABLE qp (id bigint, k int, g int, val int) PARTITION BY LIST (k);
SELECT format('CREATE TABLE qp%s PARTITION OF qp FOR VALUES IN (%s)', i, i) FROM generate_series(0, 63) i \gexec
INSERT INTO qp SELECT i, i % 64, i % 7, i % 100 FROM generate_series(1, 32000) i;
CREATE INDEX qp_col ON qp USING sift_col (id, k, g, val);
CREATE TABLE qs (LIKE qp) PARTITION BY LIST (k);
SELECT format('CREATE TABLE qs%s PARTITION OF qs FOR VALUES IN (%s)', i, i) FROM generate_series(0, 7) i \gexec
INSERT INTO qs SELECT i, i % 8, i % 7, i % 100 FROM generate_series(1, 4000) i;
CREATE INDEX qs_col ON qs USING sift_col (id, k, g, val);
VACUUM ANALYZE qp, qs;
SET enable_seqscan = off;
SELECT runs_in_scan('SELECT g, count(*), sum(val) FROM qp GROUP BY g') AS scan,
	round((node_cost('SELECT g, count(*), sum(val) FROM qp GROUP BY g') / node_cost('SELECT g, count(*), sum(val) FROM qs GROUP BY g'))::numeric, 1) AS cost_ratio_64_to_8;
RESET enable_seqscan;
SELECT same('SELECT g, count(*), sum(val) FROM qp GROUP BY g') AS template,
	same('SELECT count(*), sum(val), min(id), max(id) FROM qp WHERE k IN (3, 40, 63)') AS pruned;

-- a partition with no sift index of the others, and one more without any: the scan reads what each has, or the plan is PostgreSQL's; every answer is the same
CREATE TABLE qp64 (id bigint, k int, g int, val int);
INSERT INTO qp64 SELECT i, 64, i % 7, i % 100 FROM generate_series(1, 500) i;
CREATE INDEX qp64_col ON qp64 USING sift_col (id, g, k, val);
ALTER TABLE qp ATTACH PARTITION qp64 FOR VALUES IN (64);
VACUUM ANALYZE qp64;
SELECT same('SELECT g, count(*), sum(val) FROM qp GROUP BY g') AS other_index;
CREATE TABLE qp65 (id bigint, k int, g int, val int);
INSERT INTO qp65 SELECT i, 65, i % 7, i % 100 FROM generate_series(1, 500) i;
ALTER TABLE qp ATTACH PARTITION qp65 FOR VALUES IN (65);
VACUUM ANALYZE qp65;
SELECT same('SELECT g, count(*), sum(val) FROM qp GROUP BY g') AS no_index;
DROP TABLE qp64, qp65;

-- a quarantined partition index: the plan reads around it, and the answers stay those of PostgreSQL
SET sift.on_corruption = quarantine;
SELECT sift._test_poke('qp7_id_k_g_val_idx', first_block, 8176, 9, 2) IS NOT NULL AS poked FROM (SELECT min(first_block) AS first_block FROM sift.col_extents('qp7_id_k_g_val_idx') WHERE what IN ('segment extent', 'part')) s;
SET enable_seqscan = off;
SET sift.agg_force = on;
SELECT sift_helpers.statement_outcome($q$ SELECT count(*) FROM qp WHERE k = 7 $q$, ': ') <> 'ok' AS detected;
RESET sift.agg_force;
RESET enable_seqscan;
SELECT count(*) AS quarantined FROM sift._quarantine() WHERE index = 'qp7_id_k_g_val_idx'::regclass;
SELECT same('SELECT g, count(*), sum(val) FROM qp GROUP BY g') AS quarantined_partition;
REINDEX INDEX qp7_id_k_g_val_idx;
RESET sift.on_corruption;

-- the parameters keep no partition: the node opens none, and answers one row without groups, no row with them
SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;
PREPARE none_total(int) AS SELECT count(*), sum(val) FROM qp WHERE k = $1;
PREPARE none_groups(int) AS SELECT g, count(*), sum(val) FROM qp WHERE k = $1 GROUP BY g ORDER BY g;
SELECT parts_of('EXECUTE none_total(1000)') AS total_parts, parts_of('EXECUTE none_groups(1000)') AS group_parts;
EXECUTE none_total(1000);
EXECUTE none_groups(1000);
EXECUTE none_total(5);
EXECUTE none_groups(5);
BEGIN;
EXECUTE none_total(1000);
SELECT count(*) AS partition_index_locks FROM pg_locks WHERE relation = 'qp0_id_k_g_val_idx'::regclass AND pid = pg_backend_pid();
COMMIT;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET debug_parallel_query = on;
EXECUTE none_total(1000);
EXECUTE none_groups(1000);
RESET debug_parallel_query;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;

-- = ANY of a parameter: priced for 1 - (1 - 1/n)^k of the partitions (k the estimated elements), between one partition and all of them; every answer is the same
PREPARE any_total(int[]) AS SELECT count(*), sum(val) FROM qp WHERE k = ANY ($1);
PREPARE one_total(int) AS SELECT count(*), sum(val) FROM qp WHERE k = $1;
SELECT node_cost('EXECUTE any_total(''{1,2}'')') > node_cost('EXECUTE one_total(1)') AS above_one,
	node_cost('EXECUTE any_total(''{1,2}'')') < node_cost('SELECT count(*), sum(val) FROM qp') AS below_all;
SELECT parts_of('EXECUTE any_total(''{1,2,1000}'')') AS any_parts;
EXECUTE any_total('{1,2,1000}');
EXECUTE any_total('{1000}');
EXECUTE any_total(NULL);
DEALLOCATE ALL;
RESET enable_seqscan;
RESET plan_cache_mode;
SELECT same('SELECT count(*), sum(val) FROM qp WHERE k = ANY (''{1,2,1000}''::int[])') AS any_parity,
	same('SELECT count(*), sum(val) FROM qp WHERE k = 1000') AS none_parity,
	same('SELECT g, count(*) FROM qp WHERE k = 1000 GROUP BY g') AS none_group_parity;
DROP TABLE qp, qs;
DROP FUNCTION node_cost(text), parts_of(text), same(text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
