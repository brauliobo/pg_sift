-- The aggregate pushdown prices the scan of each candidate once and every arm of its plan reads that one price: competing indexes, a summary that covers part of
-- the rows, a parameter in a generic plan, partitions, an unnest, a lookup join and a row Top-N give the same winner, the same costs and the same planning reads
-- whether the diagnostics of the arms are noted or not, and on repeated planning; and their rows are those of the normal plan.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
-- statistics of every row: the costs are exact from run to run
SET default_statistics_target = 300;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE bse_facts (id int NOT NULL, kind int NOT NULL, day int NOT NULL, amount int NOT NULL, tags jsonb NOT NULL) WITH (autovacuum_enabled = false);
-- eight granules (65536 rows): zone-map range pruning and partial-summary coverage separate the competing indexes and summaries
INSERT INTO bse_facts SELECT i, i % 7, i / 2048, i % 1000, jsonb_build_array('t' || i % 5, 't' || i % 3) FROM generate_series(0, 65535) i;
CREATE TABLE bse_dims (kind int PRIMARY KEY, name text NOT NULL);
INSERT INTO bse_dims SELECT k, 'kind_' || k FROM generate_series(0, 6) k;
VACUUM (FREEZE, ANALYZE) bse_facts, bse_dims;
-- two indexes compete for each scan, and two summaries of the second for each aggregate
CREATE INDEX bse_by_id ON bse_facts USING sift_col (id, kind, day, amount) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX bse_by_day ON bse_facts USING sift_col (id, kind, day, amount, tags) WITH (key_order = 'day,id', preagg = 'off');
CREATE INDEX bse_sum_kind ON bse_facts USING sift_preagg (kind, day) INCLUDE (amount)
	WITH (base = 'bse_by_day', granularity = 'granule', measures = 'count(*),sum(amount)');
CREATE INDEX bse_sum_day ON bse_facts USING sift_preagg (day) INCLUDE (amount)
	WITH (base = 'bse_by_day', granularity = 'granule', measures = 'count(*),sum(amount)');
-- rows past the summaries: they answer part of the rows only
INSERT INTO bse_facts SELECT i, i % 7, i / 2048, i % 1000, jsonb_build_array('t' || i % 5) FROM generate_series(65536, 69631) i;
ANALYZE bse_facts;

CREATE TABLE bse_parts (id int NOT NULL, kind int NOT NULL, amount int NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE bse_parts_lo PARTITION OF bse_parts FOR VALUES FROM (0) TO (8192) WITH (autovacuum_enabled = false);
CREATE TABLE bse_parts_hi PARTITION OF bse_parts FOR VALUES FROM (8192) TO (16384) WITH (autovacuum_enabled = false);
INSERT INTO bse_parts SELECT i, i % 7, i % 1000 FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) bse_parts_lo, bse_parts_hi;
CREATE INDEX bse_parts_lo_col ON bse_parts_lo USING sift_col (id, kind, amount);
CREATE INDEX bse_parts_hi_col ON bse_parts_hi USING sift_col (id, kind, amount);
ANALYZE bse_parts;

CREATE TABLE bse_queries (name text PRIMARY KEY, q text NOT NULL);
INSERT INTO bse_queries VALUES
	('grouped', 'SELECT kind, count(*), sum(amount) FROM bse_facts GROUP BY kind'),
	('day range', 'SELECT kind, count(*), sum(amount) FROM bse_facts WHERE day BETWEEN 3 AND 20 GROUP BY kind'),
	('kind range', 'SELECT day, count(*) FROM bse_facts WHERE kind IN (2, 3) GROUP BY day'),
	('partitions', 'SELECT kind, count(*), sum(amount) FROM bse_parts GROUP BY kind'),
	('unnest', 'SELECT t, count(*) FROM bse_facts, jsonb_array_elements_text(tags) t GROUP BY t'),
	('lookup join', 'SELECT d.name, count(*), sum(f.amount) FROM bse_facts f JOIN bse_dims d USING (kind) GROUP BY d.name'),
	('row top-n', 'SELECT id, amount FROM bse_facts WHERE day < 3 ORDER BY amount DESC, id LIMIT 5');

-- the plan of q: its top node's costs, the provider and index of the plan, and the blocks the planning read
CREATE FUNCTION pg_temp.planned(q text, force bool, noted bool, OUT cost text, OUT provider text, OUT planning int) LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.agg_force', force::text, true);
	PERFORM set_config('sift.count_refusals', noted::text, true);
	EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO j;
	cost := (j #>> '{0,Plan,Startup Cost}') || '..' || (j #>> '{0,Plan,Total Cost}');
	provider := concat_ws(' ', jsonb_path_query_first(j, 'strict $.** ? (exists(@."Custom Plan Provider"))."Custom Plan Provider"') #>> '{}',
		(SELECT string_agg(DISTINCT v #>> '{}', ',') FROM jsonb_path_query(j, 'strict $.**."Index Name"') v));
	planning := coalesce((j #>> '{0,Planning,Shared Hit Blocks}')::int, 0) + coalesce((j #>> '{0,Planning,Shared Read Blocks}')::int, 0) +
		coalesce((j #>> '{0,Planning,Local Hit Blocks}')::int, 0) + coalesce((j #>> '{0,Planning,Local Read Blocks}')::int, 0);
END $$;

CREATE FUNCTION pg_temp.analyzed(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
	RETURN j;
END $$;

CREATE TEMP TABLE bse_plans AS
SELECT name, force, noted, attempt, (pg_temp.planned(q, force, noted)).*
FROM bse_queries, (VALUES (false), (true)) f(force), (VALUES (false), (true)) n(noted), generate_series(1, 3) attempt
ORDER BY name, force, noted, attempt;

-- B-01. The winner and its costs, natural and forced
SELECT name, force, provider, cost FROM bse_plans WHERE NOT noted AND attempt = 3 ORDER BY name, force;

-- B-02. Noting the arms and planning again change neither the plan nor what the planning reads
SELECT name, force, count(DISTINCT cost) AS costs, count(DISTINCT provider) AS providers, count(DISTINCT planning) FILTER (WHERE attempt > 1) AS planning_reads
FROM bse_plans GROUP BY name, force ORDER BY name, force;

-- B-03. The price each arm noted, of the same scan estimate as the plan's
SELECT name, arm, used, round(scan_cost::numeric, 2) AS scan_cost, round(normal_cost::numeric, 2) AS normal_cost
FROM bse_queries, sift.explain_why(q) ORDER BY name, arm, scan_cost;

-- B-04. The summaries answer part of the rows of the grouped scan, and the scan reads the rest
SELECT name, (a #>> '{Sift,Granules,Answered From Stored Aggregates}')::int > 0 AS answered, (a #>> '{Sift,Granules,Scanned}')::int > 0 AS scanned
FROM bse_queries, jsonb_path_query_first(pg_temp.analyzed(q), 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') a
WHERE name IN ('grouped', 'day range') ORDER BY name;

-- B-05. A parameter in the generic plan of a prepared statement: the plan of its constant, and noting its arms changes nothing
PREPARE bse_param(int) AS SELECT kind, count(*), sum(amount) FROM bse_facts WHERE day >= $1 GROUP BY kind;
SET plan_cache_mode = force_generic_plan;
SELECT noted, count(DISTINCT cost) AS costs, count(DISTINCT provider) AS providers, count(DISTINCT planning) FILTER (WHERE attempt > 1) AS planning_reads
FROM (VALUES (false), (true)) n(noted), generate_series(1, 3) attempt, pg_temp.planned('EXECUTE bse_param(30)', false, noted)
GROUP BY noted ORDER BY noted;
CREATE TEMP TABLE bse_param_got AS EXECUTE bse_param(30);
RESET plan_cache_mode;

-- B-06. Every query gives the rows of the normal plan, natural and forced
SELECT name, sift_helpers.agg_check(q) AS natural, sift_helpers.agg_check(q, true) AS forced FROM bse_queries ORDER BY name;
BEGIN;
SET LOCAL sift.enable_agg = off;
CREATE TEMP TABLE bse_param_want ON COMMIT DROP AS SELECT kind, count(*), sum(amount) FROM bse_facts WHERE day >= 30 GROUP BY kind;
SELECT sift_helpers.table_diff('bse_param_got', 'bse_param_want') AS param_differences, (SELECT count(*) FROM bse_param_got) AS param_groups;
COMMIT;

DEALLOCATE bse_param;
DROP TABLE bse_queries, bse_plans, bse_param_got, bse_parts, bse_facts, bse_dims;
DROP EXTENSION pg_sift_helpers;
