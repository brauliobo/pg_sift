-- A Sift Aggregate over many partitions alike prices three of them for all, and gives the price every partition priced alone gives; a partition with no index of the others, or whose
-- index is quarantined, keeps every answer of the plan without the extension. A generic plan whose parameters keep no partition opens none and answers as SQL does over no row: one row of
-- an aggregate without groups, no row of one with them, serial or parallel; a join that keeps the rows of its dimension opens the first partition, whose quals pass no row. = ANY of a
-- parameter is priced for the share of partitions its elements keep. Partitions of skewed sizes priced by three of them cost what they cost one by one.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
\ir test/common/sql/agg/base.sql

\ir test/common/sql/agg/same.sql

CREATE FUNCTION node_costs(q text) RETURNS float8[] LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ 'Sift Aggregate' THEN RETURN regexp_match(l, 'cost=(-?[0-9.]+)\.\.(-?[0-9.]+)')::float8[]; END IF;
	END LOOP;
	RETURN NULL;
END $$;
CREATE FUNCTION node_cost(q text) RETURNS float8 LANGUAGE sql AS $$ SELECT (node_costs(q))[2] $$;
CREATE FUNCTION parts_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Partitions (Considered|Removed):|Sift Aggregate' THEN r := r || btrim(regexp_replace(l, '\(actual.*\)', '')) || ' '; END IF;
	END LOOP;
	RETURN btrim(r);
END $$;
CREATE FUNCTION plan_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Gather|Sift Aggregate|Partitions Considered' THEN r := r || btrim(l) || ' '; END IF;
	END LOOP;
	RETURN btrim(r);
END $$;
-- the sorted rows of a statement; psame(name, q, arg) prepares q as name (planned at its first EXECUTE, with the settings of the session) and compares its rows for arg with those of
-- q with the literal arg and the aggregate scan off
CREATE FUNCTION prows(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r record; s text[] := '{}';
BEGIN
	FOR r IN EXECUTE q LOOP s := s || to_jsonb(r)::text; END LOOP;
	RETURN array_to_string(ARRAY(SELECT x FROM unnest(s) x ORDER BY 1), ',');
END $$;
CREATE FUNCTION psame(name text, q text, arg text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	a := prows(replace(q, '$1', arg));
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('PREPARE %I AS %s', name, q);
	b := prows(format('EXECUTE %I(%s)', name, arg));
	RETURN CASE WHEN a = b THEN 'same' ELSE format('DIFF off=%s on=%s', left(a, 200), left(b, 200)) END;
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
CREATE TABLE qd (g int, name text);
INSERT INTO qd SELECT i, 'd' || i FROM generate_series(0, 9) i;
-- read by an index with seqscan off: no plan pays disable_cost for qd, which hides the costs of the plans inside the 1% fuzz of PostgreSQL 17
CREATE INDEX qd_g ON qd (g);
ANALYZE qd;
SELECT psame('none_dist', 'SELECT k, count(DISTINCT val) AS n FROM qp WHERE k = $1 GROUP BY k', '1000') AS part_finish,
	psame('none_having', 'SELECT count(*) AS n FROM qp WHERE k = $1 HAVING count(*) > 0', '1000') AS having,
	psame('none_rollup', 'SELECT g, val % 2 AS v, count(*) AS n FROM qp WHERE k = $1 GROUP BY ROLLUP (g, val % 2)', '1000') AS rollup,
	psame('none_sets', 'SELECT g, val AS v, count(*) AS n FROM qp WHERE k = $1 GROUP BY GROUPING SETS ((g), (val), ())', '1000') AS sets,
	psame('none_not_all', 'SELECT count(*) AS n, sum(val) AS s FROM qp WHERE k <> ALL ($1)', format('%L', (SELECT array_agg(i) FROM generate_series(0, 63) i))) AS not_all;
SELECT parts_of('EXECUTE none_dist(1000)') AS dist_parts, parts_of('EXECUTE none_having(1000)') AS having_parts;
\set left 'SELECT d.g, count(f.val) AS n, sum(f.val) AS s FROM qd d LEFT JOIN qp f ON f.g = d.g AND f.k = $1 GROUP BY d.g'
\set right 'SELECT d.g, count(f.val) AS n FROM qp f RIGHT JOIN qd d ON f.g = d.g AND f.k = $1 GROUP BY d.g'
\set full 'SELECT d.g AS dg, f.g AS fg, count(f.val) AS n FROM qd d FULL JOIN (SELECT * FROM qp WHERE k = $1) f ON f.g = d.g GROUP BY d.g, f.g'
\set anti 'SELECT count(*) AS n FROM qd d WHERE NOT EXISTS (SELECT FROM qp f WHERE f.g = d.g AND f.k = $1)'
SELECT psame('s_left', :'left', '1000') AS s_left, psame('s_right', :'right', '1000') AS s_right, psame('s_full', :'full', '1000') AS s_full, psame('s_anti', :'anti', '1000') AS s_anti;
SELECT plan_of('EXECUTE s_left(1000)') AS left_plan, plan_of('EXECUTE s_anti(1000)') AS anti_plan;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT psame('p_total', 'SELECT count(*) AS n, sum(val) AS s FROM qp WHERE k = $1', '1000') AS p_total,
	psame('p_groups', 'SELECT g, count(*) AS n, sum(val) AS s FROM qp WHERE k = $1 GROUP BY g', '1000') AS p_groups,
	psame('p_dist', 'SELECT k, count(DISTINCT val) AS n FROM qp WHERE k = $1 GROUP BY k', '1000') AS p_dist;
SELECT psame('p_left', :'left', '1000') AS p_left, psame('p_right', :'right', '1000') AS p_right, psame('p_full', :'full', '1000') AS p_full, psame('p_anti', :'anti', '1000') AS p_anti;
SELECT plan_of('EXECUTE p_total(1000)') AS total_plan, plan_of('EXECUTE p_left(1000)') AS left_plan;
RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
DROP TABLE qd;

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

-- skewed partitions: one holds every row but one per other partition; three of 16 priced for all cost what the 8 of the same shape priced one by one cost, with 8 more partitions of
-- one row (which the single-row partition costs alone), whether it emits few groups or one a row
CREATE TABLE qk (id bigint, k int, g int, val int) PARTITION BY LIST (k);
SELECT format('CREATE TABLE qk%s PARTITION OF qk FOR VALUES IN (%s)', i, i) FROM generate_series(0, 15) i \gexec
INSERT INTO qk SELECT i, 0, i % 7, i % 100 FROM generate_series(1, 20000) i;
INSERT INTO qk SELECT i, i, i % 7, i % 100 FROM generate_series(1, 15) i;
CREATE INDEX qk_col ON qk USING sift_col (id, k, g, val);
CREATE TABLE qj (LIKE qk) PARTITION BY LIST (k);
SELECT format('CREATE TABLE qj%s PARTITION OF qj FOR VALUES IN (%s)', i, i) FROM generate_series(0, 7) i \gexec
INSERT INTO qj SELECT * FROM qk WHERE k < 8;
CREATE INDEX qj_col ON qj USING sift_col (id, k, g, val);
VACUUM ANALYZE qk, qj;
SET enable_seqscan = off;
SELECT q, c16[1] <= c16[2] AND c16[1] > 0 AS ordered, round((c16[2] / (c8[2] + 8 * one[2]))::numeric, 1) AS ratio_to_one_by_one
FROM (VALUES ('SELECT g, count(*) FROM %s GROUP BY g'), ('SELECT id, count(*) FROM %s GROUP BY id'), ('SELECT count(*), sum(val) FROM %s')) v(q),
	LATERAL (SELECT node_costs(format(q, 'qk')) AS c16, node_costs(format(q, 'qj')) AS c8, node_costs(format(q, 'qk1')) AS one) c;
RESET enable_seqscan;
DROP TABLE qk, qj;
DROP FUNCTION node_cost(text), node_costs(text), plan_of(text), psame(text, text, text), prows(text), parts_of(text), same(text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
