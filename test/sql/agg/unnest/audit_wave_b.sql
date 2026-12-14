-- The unnest of a map or a list beside other joins: the compute threads with month keys the leader computes, the dictionary-level LEFT JOIN of the element beside inner dimensions,
-- the per-fact element cubes of a two-level aggregate beside filtering dimensions, and the one-row lateral of a partial or expression unique index; every answer the normal plan's.
SET client_min_messages = warning;
SET jit = off;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/base.sql

SET work_mem = '8MB';
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE TABLE month_facts (id int PRIMARY KEY, entity_id int NOT NULL, day date, metrics jsonb) WITH (autovacuum_enabled = false);
CREATE FUNCTION verify_months(width int, major int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	q text;
	zone text;
	plan jsonb;
BEGIN
	IF (SELECT format_major FROM sift.status('month_col')) IS DISTINCT FROM major THEN
		RAISE EXCEPTION 'expected format %', major;
	END IF;
	FOREACH q IN ARRAY ARRAY[
		$q$SELECT date_trunc('month', f.day)::date AS month, kv.key, count(*) AS n, sum(f.entity_id) AS total
			FROM month_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2$q$,
		$q$SELECT date_trunc('month', f.day)::date AS month, split_part(kv.key, 'l', 1) AS key, count(*) AS n, round(sum(kv.value::float8)::numeric, 2) AS total
			FROM month_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2$q$]
	LOOP
		FOREACH zone IN ARRAY CASE WHEN width = 4 THEN ARRAY['UTC', 'Pacific/Kiritimati'] ELSE ARRAY['UTC'] END
		LOOP
			PERFORM set_config('TimeZone', zone, true);
			PERFORM set_config(s, 'on', true) FROM unnest(ARRAY['sift.enable_agg', 'sift.enable_scan', 'sift.enable_col_scan']) s;
			EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE expanded AS ' || q INTO plan;
			plan := plan->0->'Plan';
			IF (plan->>'Custom Plan Provider' = 'Sift Aggregate' AND plan->'Expansion' ? 'Lateral jsonb_each_text'
				AND (plan->>'Actual Loops')::int = 1 AND (plan#>>'{Sift,Granules,Scanned}')::int > 0
				AND (plan#>>'{Sift,I/O and Memory,Peak Memory}')::bigint BETWEEN 1 AND 524288 AND (plan#>>'{Sift,I/O and Memory,Spill Count}')::int = 0
				AND (plan->>'Temp Read Blocks')::int = 0 AND (plan->>'Temp Written Blocks')::int = 0 AND (plan->>'WAL Bytes')::int = 0) IS NOT TRUE THEN
				RAISE EXCEPTION 'unexpected month expansion %', plan;
			END IF;
			PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['sift.enable_agg', 'sift.enable_scan', 'sift.enable_col_scan']) s;
			EXECUTE 'CREATE TEMP TABLE native AS ' || q;
			IF (SELECT coalesce(sum(n), 0) FROM expanded) <> 1024 * greatest(width, 0) OR
				EXISTS ((TABLE expanded EXCEPT ALL TABLE native) UNION ALL (TABLE native EXCEPT ALL TABLE expanded)) THEN
				RAISE EXCEPTION 'wrong month expansion for %, %, %', width, zone, q;
			END IF;
			DROP TABLE expanded, native;
		END LOOP;
	END LOOP;
END $$;
\set ECHO none
SELECT CASE WHEN :'testing'::bool THEN format('SET sift.test_create_format1 = %L', major = 1) END,
	'TRUNCATE month_facts',
	format($s$INSERT INTO month_facts SELECT i, i %% 6, CASE WHEN i %% 67 <> 0 THEN date '1994-12-29' + i %% 66 END,
		CASE %1$s WHEN -1 THEN NULL WHEN 0 THEN '{}'::jsonb ELSE
			(SELECT jsonb_object_agg('k' || lpad(k::text, 2, '0') || 'l', 10 + k + i %% 10) FROM generate_series(1, %1$s) k) END
		FROM generate_series(1, 1024) i$s$, width),
	'CREATE INDEX month_col ON month_facts USING sift_col (id, entity_id, day, metrics) WITH (paths = ''metrics.* float8'')',
	'VACUUM (FREEZE, ANALYZE) month_facts',
	'VACUUM pg_catalog.pg_depend, pg_catalog.pg_trigger',
	format('DO $$BEGIN PERFORM verify_months(%s, %s); END $$', width, major),
	'DROP INDEX month_col'
FROM (VALUES (1), (2)) f(major) CROSS JOIN (VALUES (-1), (0), (1), (4), (16)) w(width)
WHERE :'testing'::bool OR major = 2 ORDER BY major, width \gexec
\set ECHO all
DROP FUNCTION verify_months(int, int);
DROP TABLE month_facts;
RESET sift.agg_force;
RESET max_parallel_workers_per_gather;
RESET work_mem;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, period_id int NOT NULL, day date NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 6, i % 5, date '2024-01-01' + (i % 400),
	CASE WHEN i % 17 = 0 THEN NULL WHEN i % 19 = 0 THEN '{}'::jsonb
		ELSE jsonb_build_object('alpha', (i % 13) + 0.5, 'beta', (i % 7) * 1.25, 'gamma', 2.0, 'delta', i % 5) END
FROM generate_series(1, 24000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, period_id, day, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
CREATE TABLE entities (entity_id int PRIMARY KEY, name text NOT NULL);
INSERT INTO entities SELECT i, 'e' || i FROM generate_series(0, 4) i;
CREATE TABLE periods (period_id int PRIMARY KEY, label text NOT NULL);
INSERT INTO periods SELECT i, 'p' || i FROM generate_series(0, 3) i;
CREATE TABLE mappings (src_id int NOT NULL, k text NOT NULL, cat int NOT NULL);
INSERT INTO mappings VALUES (0, 'alpha', 10), (1, 'beta', 20), (2, 'alpha', 11), (3, 'gamma', 30), (4, 'delta', 40);
CREATE TABLE dims (k text NOT NULL, cat int NOT NULL);
INSERT INTO dims VALUES ('alpha', 1), ('beta', 2), ('gamma', 3), ('gamma', 4);
ANALYZE entities, periods, mappings, dims;

CREATE FUNCTION verify(label text, q text, workers int) RETURNS TABLE (tag text, same bool, node bool, nonempty bool) LANGUAGE plpgsql AS $$
DECLARE
	a text;
	b text;
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	a := runq(q, true);
	b := runq(q, false);
	RETURN QUERY SELECT label, a = b, pushed(q), a <> '[]';
END $$;

-- 1. the compute threads take month keys (date_trunc of a date the leader computes through the zone of the session) with each key or a dictionary-level split of it
SET work_mem = '64MB';
SET parallel_setup_cost = 1e9;
SET timezone = 'America/Sao_Paulo';
SELECT v.* FROM (VALUES ('month_key', $q$
	SELECT date_trunc('month', f.day)::date, kv.key, count(*), sum(f.entity_id) FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2
$q$), ('month_split', $q$
	SELECT date_trunc('month', f.day)::date, split_part(kv.key, 'l', 1), count(*), round(sum(kv.value::float8)::numeric, 2) FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2
$q$), ('month_dim', $q$
	SELECT date_trunc('month', f.day)::date, e.name, count(*) FROM facts f JOIN entities e ON e.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2
$q$)) q(l, q), LATERAL (SELECT * FROM verify(l || '_serial', q, 0) UNION ALL SELECT * FROM verify(l || '_threads', q, 2)) v;
RESET timezone;

-- 2. the dictionary answers the LEFT JOIN of the element beside two inner dimensions (one key, two keys, and a key held twice)
SELECT v.* FROM (VALUES ('dict_1key', $q$
	SELECT e.name, p.label, d.cat, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f JOIN entities e ON e.entity_id = f.entity_id JOIN periods p ON p.period_id = f.period_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv LEFT JOIN dims d ON d.k = kv.key AND d.cat < 4
	GROUP BY 1, 2, 3
$q$), ('dict_2key', $q$
	SELECT e.name, p.label, m.cat, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f JOIN entities e ON e.entity_id = f.entity_id JOIN periods p ON p.period_id = f.period_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv LEFT JOIN mappings m ON m.src_id = f.entity_id AND m.k = kv.key
	GROUP BY 1, 2, 3
$q$), ('dict_multi', $q$
	SELECT e.name, p.label, d.cat, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f JOIN entities e ON e.entity_id = f.entity_id JOIN periods p ON p.period_id = f.period_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv LEFT JOIN dims d ON d.k = kv.key
	GROUP BY 1, 2, 3
$q$), ('dict_split', $q$
	SELECT e.name, p.label, d.cat, count(*)
	FROM facts f JOIN entities e ON e.entity_id = f.entity_id JOIN periods p ON p.period_id = f.period_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv LEFT JOIN dims d ON d.k = split_part(kv.key, '_', 1) AND d.cat < 4
	GROUP BY 1, 2, 3
$q$)) q(l, q), LATERAL (SELECT * FROM verify(l || '_serial', q, 0) UNION ALL SELECT * FROM verify(l || '_threads', q, 2)) v;
RESET parallel_setup_cost;
RESET work_mem;

-- 3. per-fact element cubes answer the granules of a two-level aggregate whose rows all join a dimension once: an IN list of its keys proves it
CREATE TABLE bfacts (id int PRIMARY KEY, entity_id int NOT NULL, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO bfacts SELECT i, (i - 1) / 4000, jsonb_build_array(jsonb_build_object('sku', 'k' || (i % 3), 'qty', i % 6), jsonb_build_object('sku', 'k' || ((i + 1) % 3), 'qty', (i + 2) % 6))
FROM generate_series(1, 24000) i;
CREATE INDEX bfacts_col ON bfacts USING sift_col (id, entity_id, items) WITH (paths = 'items[]{sku text, qty int8}', buckets = 'items[].qty: [3, 4]');
VACUUM ANALYZE bfacts;
CREATE FUNCTION from_cubes(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Pre-Aggregated Granules: [1-9]' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
SET sift.agg_force = on;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET max_parallel_workers_per_gather = 0;
SELECT l, from_cubes(q), runq(q, true) = runq(q, false) AS same, runq(q, true) <> '[]' AS nonempty FROM (VALUES ('no_dims', $q$
	SELECT sku, count(*) FILTER (WHERE fq >= 3), count(*) FROM (SELECT f.id, it.sku, avg(it.qty) AS fq FROM bfacts f, jsonb_to_recordset(f.items) it(sku text, qty int8)
	GROUP BY f.id, it.sku) s GROUP BY sku
$q$), ('inner_dim_in_keys', $q$
	SELECT sku, count(*) FILTER (WHERE fq >= 3), count(*) FROM (SELECT f.id, it.sku, avg(it.qty) AS fq FROM bfacts f JOIN entities e ON e.entity_id = f.entity_id,
	jsonb_to_recordset(f.items) it(sku text, qty int8) WHERE f.entity_id IN (0, 1, 2) GROUP BY f.id, it.sku) s GROUP BY sku
$q$), ('inner_dim_in_missing_key', $q$
	SELECT sku, count(*) FILTER (WHERE fq >= 3), count(*) FROM (SELECT f.id, it.sku, avg(it.qty) AS fq FROM bfacts f JOIN entities e ON e.entity_id = f.entity_id,
	jsonb_to_recordset(f.items) it(sku text, qty int8) WHERE f.entity_id IN (3, 4, 5) GROUP BY f.id, it.sku) s GROUP BY sku
$q$), ('inner_dim_no_in', $q$
	SELECT sku, count(*) FILTER (WHERE fq >= 3), count(*) FROM (SELECT f.id, it.sku, avg(it.qty) AS fq FROM bfacts f JOIN entities e ON e.entity_id = f.entity_id,
	jsonb_to_recordset(f.items) it(sku text, qty int8) GROUP BY f.id, it.sku) s GROUP BY sku
$q$)) q(l, q);
RESET max_parallel_workers_per_gather;
RESET random_page_cost;
RESET seq_page_cost;
RESET sift.agg_force;

-- 4. a one-row lateral of a table a partial or an expression unique index holds one row of for each key, with the constant equalities of the lateral
CREATE TABLE skus (src_id int NOT NULL, sku text NOT NULL, cat int NOT NULL, active bool NOT NULL);
INSERT INTO skus SELECT e, 'k' || s, e * 10 + s, s <> 3 FROM generate_series(0, 5) e, generate_series(0, 3) s;
INSERT INTO skus SELECT e, 'k' || s, 100 + e, false FROM generate_series(0, 5) e, generate_series(0, 3) s;
CREATE UNIQUE INDEX skus_active ON skus (src_id, sku) WHERE active;
CREATE UNIQUE INDEX skus_lower ON skus (src_id, lower(sku), cat);
ANALYZE skus;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT l.cat, count(*) FROM facts f LEFT JOIN LATERAL (SELECT m.cat FROM skus m WHERE m.src_id = f.entity_id AND m.sku = 'k1' AND m.active LIMIT 1) l ON true GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT l.cat, count(*) FROM facts f LEFT JOIN LATERAL (SELECT m.cat FROM skus m WHERE m.src_id = f.entity_id AND lower(m.sku) = 'k2' AND m.cat = f.entity_id * 10 + 2 LIMIT 1) l ON true GROUP BY 1;
SELECT l, pushed(q) AS scan, runq(q, true) = runq(q, false) AS same FROM (VALUES ('partial_unique', $q$
	SELECT l.cat, count(*) FROM facts f LEFT JOIN LATERAL (SELECT m.cat FROM skus m WHERE m.src_id = f.entity_id AND m.sku = 'k1' AND m.active LIMIT 1) l ON true GROUP BY 1
$q$), ('expression_unique', $q$
	SELECT l.cat, count(*) FROM facts f LEFT JOIN LATERAL (SELECT m.cat FROM skus m WHERE m.src_id = f.entity_id AND lower(m.sku) = 'k2' AND m.cat = f.entity_id * 10 + 2 LIMIT 1) l ON true GROUP BY 1
$q$), ('partial_not_implied', $q$
	SELECT l.cat, count(*) FROM facts f LEFT JOIN LATERAL (SELECT m.cat FROM skus m WHERE m.src_id = f.entity_id AND m.sku = 'k1' ORDER BY m.cat LIMIT 1) l ON true GROUP BY 1
$q$)) q(l, q);
RESET max_parallel_workers_per_gather;

-- 5. rows the index cannot hold (a string in a float8 map, a map of 300 keys) folded from the heap beside the compute threads: their month keys and key presences are the computed ones
CREATE TABLE pfacts (id int PRIMARY KEY, day date NOT NULL, metrics jsonb, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pfacts SELECT i, date '2024-01-01' + (i % 400),
	CASE WHEN i % 997 = 0 THEN (SELECT jsonb_object_agg(CASE k WHEN 1 THEN 'alpha' WHEN 2 THEN 'beta' ELSE 'w' || k END, CASE WHEN k = 1 THEN to_jsonb('x' || i) ELSE to_jsonb(k + 0.5) END)
		FROM generate_series(1, 300) k)
		ELSE jsonb_build_object('alpha', (i % 13) + 0.5, 'beta', (i % 7) * 1.25) END,
	CASE WHEN i % 3 = 0 THEN '{"other": 1}'::jsonb ELSE jsonb_build_object('tag', 'tag-' || i % 11) END
FROM generate_series(1, 48000) i;
CREATE INDEX pfacts_col ON pfacts USING sift_col (id, day, metrics, doc) WITH (paths = 'metrics.* float8, doc.tag text');
VACUUM (FREEZE, ANALYZE) pfacts;
SET work_mem = '64MB';
SET parallel_setup_cost = 1e9;
SET timezone = 'America/Sao_Paulo';
SELECT v.* FROM (VALUES ('heap_month', $q$
	SELECT date_trunc('month', f.day)::date, kv.key, count(*), sum(f.id) FROM pfacts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2
$q$), ('heap_presence', $q$
	SELECT f.doc ? 'tag', kv.key, count(*), sum(f.id) FROM pfacts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv GROUP BY 1, 2
$q$)) q(l, q), LATERAL (SELECT * FROM verify(l || '_serial', q, 0) UNION ALL SELECT * FROM verify(l || '_threads', q, 2)) v;
RESET timezone;
RESET parallel_setup_cost;
RESET work_mem;

DROP FUNCTION verify(text, text, int), from_cubes(text), outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
DROP TABLE facts, entities, periods, mappings, dims, bfacts, skus, pfacts;
