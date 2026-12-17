-- Small dimension CTEs in the shapes of analytics statements: a UNION ALL of two sets of entities, each tagged with its set, and a dimension joined to the one the facts reference
-- (parent.label_a), grouped with a VALUES list of periods and GROUPING SETS. Each is one Sift Aggregate with the dimensions as lookups, and the rows are the normal plan's.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE dim_b (id int PRIMARY KEY, label_a text NOT NULL);
INSERT INTO dim_b SELECT g, 'parent_' || g FROM generate_series(0, 2) g;
CREATE TABLE dim_a (id int PRIMARY KEY, label_a text NOT NULL, parent_id int NOT NULL);
INSERT INTO dim_a SELECT g, 'label_' || (g % 5), g % 3 FROM generate_series(1, 40) g;
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int NOT NULL, created_at date NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + g % 40, date '2025-01-01' + g % 300,
  CASE WHEN g % 23 = 0 THEN NULL ELSE jsonb_build_object('overall', (g * 7 % 500) / 10.0) END
FROM generate_series(1, 30000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, created_at, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE dim_a, dim_b;

CREATE FUNCTION checked(q text, OUT sift_aggregate bool, OUT cte_scans int, OUT differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	sift_aggregate := false; cte_scans := 0;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		sift_aggregate := sift_aggregate OR l ~ 'Custom Scan \(Sift Aggregate\)';
		cte_scans := cte_scans + (l ~ 'CTE Scan')::int;
	END LOOP;
	differences := sift_helpers.agg_differences_min_10_rows(q);
END $$;

-- the sets of entities as a UNION ALL CTE: grouped by set, by set and period, and read twice (once as a join, once as an IN list)
SELECT 'union sets' AS shape, * FROM checked($q$
	WITH base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a <> 'label_1'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, f.dim_a_id, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN entities e ON e.id = f.dim_a_id WHERE f.created_at >= date '2025-02-01' GROUP BY 1, 2$q$);
SELECT 'union sets, periods' AS shape, * FROM checked($q$
	WITH periods(period, lo, hi) AS (VALUES ('cur', date '2025-06-01', date '2025-10-27'), ('prev', date '2025-01-01', date '2025-05-31')),
	     base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a <> 'label_1'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, p.period, f.dim_a_id, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN entities e ON e.id = f.dim_a_id JOIN periods p ON f.created_at BETWEEN p.lo AND p.hi
	GROUP BY GROUPING SETS ((e.set, p.period, f.dim_a_id), (e.set))$q$);
SELECT 'union sets, read twice' AS shape, * FROM checked($q$
	WITH base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a = 'label_2'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, f.dim_a_id, count(*) FROM facts f JOIN entities e ON e.id = f.dim_a_id GROUP BY 1, 2
	UNION ALL SELECT 'all', f.dim_a_id, count(*) FROM facts f WHERE f.dim_a_id IN (SELECT id FROM entities) GROUP BY 2$q$);

-- the label of the dimension and of its parent, with the periods of a VALUES list and GROUPING SETS
SELECT 'joined dimension' AS shape, * FROM checked($q$
	WITH periods(period, lo, hi) AS (VALUES ('cur', date '2025-06-01', date '2025-10-27'), ('prev', date '2025-01-01', date '2025-05-31'))
	SELECT p.period, d.label_a, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN periods p ON f.created_at BETWEEN p.lo AND p.hi JOIN dim_a d ON d.id = f.dim_a_id
	GROUP BY GROUPING SETS ((p.period, d.label_a), (p.period))$q$);
SELECT 'parent dimension' AS shape, * FROM checked($q$
	SELECT p.period, parent.label_a AS parent_label, d.label_a, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN (VALUES ('cur', daterange('2025-06-01', '2025-10-27', '[]')), ('prev', daterange('2025-01-01', '2025-05-31', '[]'))) p(period, r) ON f.created_at <@ p.r
	JOIN dim_a d ON d.id = f.dim_a_id JOIN dim_b parent ON parent.id = d.parent_id
	GROUP BY GROUPING SETS ((p.period, parent.label_a), (p.period, d.label_a), (p.period))$q$);
DROP TABLE facts, dim_a, dim_b;
DROP FUNCTION checked(text);
DROP EXTENSION pg_sift_helpers;

-- Priced inlining of a materialized dimension filtered by a membership relation.
CREATE TABLE dims (id int PRIMARY KEY, name text NOT NULL, divisor int NOT NULL);
INSERT INTO dims SELECT g, 'label ' || g, g % 2 FROM generate_series(1, 40) g;
CREATE TABLE grp_dims (group_id int NOT NULL, dim_id int NOT NULL, deleted_at date);
CREATE UNIQUE INDEX grp_dims_active ON grp_dims (group_id, dim_id) WHERE deleted_at IS NULL;
INSERT INTO grp_dims VALUES (1, 1, NULL), (1, 3, NULL), (1, 5, '2025-01-01'), (2, 5, NULL);
CREATE TABLE facts (id int NOT NULL, dim_id int NOT NULL, kind int NOT NULL, score int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + g % 40, g % 3, g % 97 FROM generate_series(1, 16384) g;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, kind, score)
  WITH (scope = 'group_id: dim_id -> grp_dims(dim_id, group_id) using grp_dims_active max_multiplicity(3)');
VACUUM (FREEZE, ANALYZE) dims, grp_dims, facts;

CREATE FUNCTION pg_temp.checked(q text, OUT aggregate_scan bool, OUT scope_routes int, OUT cte_scan bool, OUT same_result bool, OUT result_state text)
LANGUAGE plpgsql AS $$
DECLARE
  plan text;
  scan_on bool;
  result_rows text[];
  pg_rows text[];
  states text[] := '{}';
  errors text[] := '{}';
BEGIN
  aggregate_scan := false; scope_routes := 0; cte_scan := false;
  FOREACH scan_on IN ARRAY ARRAY[false, true] LOOP
    PERFORM set_config('sift.enable_agg', scan_on::text, true);
    BEGIN
      IF scan_on THEN
        FOR plan IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
          aggregate_scan := aggregate_scan OR plan ~ 'Custom Scan \(Sift (Two-Level )?Aggregate\)';
          scope_routes := scope_routes + (plan LIKE '%Scope Route:%')::int;
          cte_scan := cte_scan OR plan ~ 'CTE Scan on dim_scope\M';
        END LOOP;
      END IF;
      EXECUTE format('SELECT array_agg(r::text ORDER BY r::text) FROM (%s) r', q) INTO result_rows;
      states := array_append(states, '00000');
    EXCEPTION WHEN division_by_zero OR cardinality_violation OR datetime_field_overflow
                OR invalid_text_representation OR invalid_parameter_value THEN
      states := array_append(states, SQLSTATE);
      errors := array_append(errors, SQLERRM);
      result_rows := NULL;
    END;
    IF NOT scan_on THEN pg_rows := result_rows; END IF;
  END LOOP;
  same_result := states[1] = states[2] AND pg_rows IS NOT DISTINCT FROM result_rows
    AND (states[1] = '00000' OR errors[1] = errors[2]);
  result_state := states[2];
END $$;

\set members 'SELECT dim_id FROM grp_dims WHERE deleted_at IS NULL AND group_id IN (1)'
\set body 'SELECT d.*, jsonb_build_object(''id'', d.id, ''label'', d.name) AS info FROM dims d WHERE d.id IN (' :members ')'
\set join_query 'SELECT f.kind, count(*), sum(f.score) FROM facts f JOIN dim_scope d ON d.id = f.dim_id GROUP BY 1'
\set sub_query 'SELECT f.kind, count(*), sum(f.score) FROM facts f WHERE f.dim_id IN (SELECT id FROM dim_scope) GROUP BY 1'

\pset format unaligned
-- Format 1 keeps the shared copy when the rewritten semi-join has no Sift aggregate path.
-- Single-level materialized dim_scope CTEs route conservatively without inlining; multi-level readers still inline when safe.
WITH cases(name, keep_cte, routes, q) AS (VALUES
 ('one reader', true, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
                    fact_rows AS (SELECT f.*, d.name FROM facts f JOIN dim_scope d ON d.id = f.dim_id)
                    SELECT kind, name, count(*), sum(score) FROM fact_rows GROUP BY 1, 2'),
 ('two readers', false, 2, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ') ' || :'join_query' || ' UNION ALL ' || :'sub_query'),
 ('implicit materialization', false, 2, 'WITH dim_scope AS (' || :'body' || ') ' || :'join_query' || ' UNION ALL ' || :'sub_query'),
 ('raising qual', true, 0, 'WITH dim_scope AS MATERIALIZED (SELECT * FROM dims WHERE 1 / divisor > 0) ' || :'join_query'),
 ('raising IN', true, 0, 'WITH dim_scope AS MATERIALIZED (SELECT * FROM dims WHERE id IN (SELECT 1 / group_id FROM grp_dims WHERE 1 / (1 - group_id) > 0)) ' || :'join_query'),
 ('raising scalar', true, 0, 'WITH dim_scope AS MATERIALIZED (SELECT * FROM dims WHERE id = (' || :'members' || ')) ' || :'join_query'),
 ('outer error barrier', true, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ')
                             SELECT f.kind, count(*) FROM facts f JOIN dim_scope d ON d.id = f.dim_id WHERE 1 / d.divisor > 0 GROUP BY 1'),
 ('raising fact reader', true, 0, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
   fact_rows AS MATERIALIZED (SELECT f.* FROM facts f JOIN dim_scope d ON d.id = f.dim_id WHERE 1 / d.divisor > 0)
   SELECT kind, count(*), sum(score) FROM fact_rows GROUP BY 1 UNION ALL ' || :'join_query'),
 ('volatile', true, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ' AND random() < 2) ' || :'join_query'),
 ('limited', true, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ' ORDER BY id LIMIT 1) ' || :'join_query'),
 ('unrelated', true, 0, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ')
                   SELECT count(*) FROM facts UNION ALL SELECT count(*) FROM dim_scope'),
 ('copy budget', true, 0, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
                     fact_rows AS NOT MATERIALIZED (SELECT f.* FROM facts f JOIN dim_scope d ON d.id = f.dim_id) ' ||
                    (SELECT string_agg('SELECT count(*) FROM fact_rows', ' UNION ALL ') FROM generate_series(1, 33)))
)
SELECT name, cte_scan = expected_keep AND scope_routes = expected_routes
             AND (expected_routes = 0 OR aggregate_scan) AS plan_ok, same_result, result_state
FROM cases,
  LATERAL (SELECT current_setting('sift.test_create_format1', true) IS NOT DISTINCT FROM 'on' OR keep_cte,
                  CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE routes END)
          format(expected_keep, expected_routes),
  LATERAL pg_temp.checked(q) ORDER BY name;
CREATE FUNCTION pg_temp.constant_readers(source regclass, first_reader text)
RETURNS TABLE(name text, same_result bool, result_state text) LANGUAGE sql AS $$
  SELECT cases.name, checked.same_result, checked.result_state
  FROM (VALUES
    ('division by zero', '0 AS z', 'bigint', 'sum(1 / z)'),
    ('date overflow', 'DATE ''5874897-12-31'' AS dt', 'date', 'max(dt + 1)'),
    ('invalid integer', '''bad''::text AS txt', 'bigint', 'sum(txt::int)')
  ) cases(name, projection, result_type, aggregate),
  LATERAL pg_temp.checked(format(
    'WITH dim_scope AS (SELECT id, %s FROM %s WHERE id > 999999)
     SELECT count(*), NULL::%s FROM %s
     UNION ALL SELECT 0, %s FROM dim_scope', projection, source, result_type, first_reader, aggregate)) checked
  ORDER BY cases.name
$$;
SELECT * FROM pg_temp.constant_readers('dims', 'facts f JOIN dim_scope d ON d.id = f.dim_id');
CREATE INDEX dims_journal ON dims USING sift_col (id) WITH (track_changes = 'id');
SELECT * FROM pg_temp.constant_readers('dims', 'facts f JOIN dim_scope d ON d.id = f.dim_id');
SELECT * FROM pg_temp.constant_readers('facts', 'dim_scope');
SELECT same_result, result_state FROM pg_temp.checked($q$
  WITH dim_scope AS (SELECT s.id, s.z FROM (SELECT id, 0 AS z FROM facts WHERE id > 999999) s)
  SELECT count(*) FROM dim_scope UNION ALL SELECT sum(1 / z) FROM dim_scope
$q$);
COMMENT ON INDEX grp_dims_dim_id_group_id_sift_journal IS 'user-managed scope journal';
\set body 'SELECT d.id, jsonb_build_object(''id'', d.id, ''name'', d.name) AS info FROM dims d WHERE d.id IN (' :members ')'
WITH cases(name, keep_cte, routes, q) AS (VALUES
 ('journaled dimension', true, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ')
                             SELECT d.info, count(*), sum(f.score) FROM facts f JOIN dim_scope d ON d.id = f.dim_id GROUP BY 1'),
 ('journaled dimension, two readers', false, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
                                          counts AS (SELECT f.dim_id, count(*) FROM facts f JOIN dim_scope d ON d.id = f.dim_id GROUP BY 1)
                                          SELECT counts.*, d.info FROM counts JOIN dim_scope d ON d.id = counts.dim_id'),
 ('dimension-dependent lateral reader', true, 0, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
   fact_rows AS MATERIALIZED (
     SELECT f.kind, f.score, j.item FROM facts f JOIN dim_scope d ON d.id = f.dim_id
     CROSS JOIN LATERAL (
       SELECT item FROM jsonb_to_recordset(jsonb_build_array(jsonb_build_object(''item'', d.id))) AS r(item int)
     ) j
   )
   SELECT kind, count(*), sum(item) FROM fact_rows GROUP BY 1 UNION ALL ' || :'join_query'),
 ('fact-only raising reader', false, 1, 'WITH dim_scope AS MATERIALIZED (' || :'body' || '),
   fact_rows AS MATERIALIZED (
     SELECT f.kind, f.score, j.item FROM facts f JOIN dim_scope d ON d.id = f.dim_id
     CROSS JOIN LATERAL jsonb_to_recordset(jsonb_build_array(jsonb_build_object(''item'', f.score))) AS j(item int)
   )
   SELECT kind, count(*), sum(item) FROM fact_rows GROUP BY 1 UNION ALL ' || :'join_query'),
 ('same relation', true, 0, 'WITH dim_scope AS MATERIALIZED (' || :'body' || ')
                       SELECT count(*) FROM dims p JOIN dim_scope d ON d.id = p.id')
)
SELECT name, cte_scan = expected_keep AND scope_routes = expected_routes
             AND (expected_routes = 0 OR aggregate_scan) AS plan_ok, same_result, result_state
FROM cases,
  LATERAL (SELECT current_setting('sift.test_create_format1', true) IS NOT DISTINCT FROM 'on' OR keep_cte,
                  CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE routes END)
          format(expected_keep, expected_routes),
  LATERAL pg_temp.checked(q) ORDER BY name;
-- The dimension returns no rows. Its constants must stay behind the materialization boundary at planning time.
WITH cases(name, projection, result_type, aggregate) AS (VALUES
  ('division by zero', '0 AS z', 'bigint', 'sum(1 / z)'),
  ('date overflow', 'DATE ''5874897-12-31'' AS dt', 'date', 'max(dt + 1)'),
  ('invalid integer', '''bad''::text AS txt', 'bigint', 'sum(txt::int)')
)
SELECT name, cte_scan, same_result, result_state
FROM cases, LATERAL pg_temp.checked(format(
  'WITH dim_scope AS MATERIALIZED (
     SELECT d.id, %s FROM dims d WHERE d.id > 40 AND d.id IN (%s)
   )
   SELECT count(*), NULL::%s FROM facts f JOIN dim_scope d ON d.id = f.dim_id
   UNION ALL SELECT 0, %s FROM dim_scope', projection, :'members', result_type, aggregate))
ORDER BY name;
-- PG 18 stores GROUP BY expressions in RTE_GROUP->groupexprs rather than targetList.
SELECT name, same_result, result_state
FROM (VALUES
  ('group by expr dim CTE',
   format('WITH dim_scope AS (SELECT d.id, 0 AS z FROM dims d WHERE d.id > 40 AND d.id IN (%s))
           SELECT count(*) FROM facts f JOIN dim_scope k ON k.id = f.dim_id
           UNION ALL SELECT count(*) FROM dim_scope GROUP BY 1 / (z + 0)', :'members')),
  ('group by expr shared_cte',
   'WITH f AS (SELECT id, 0 AS z FROM facts WHERE id > 999999)
    SELECT count(*) FROM f
    UNION ALL SELECT count(*) FROM f GROUP BY 1 / (z + 0)')
) AS cases(name, q),
LATERAL pg_temp.checked(q)
ORDER BY name;

CREATE TABLE direct_scopes (dim_id int);
INSERT INTO direct_scopes VALUES (1), (1), (3), (5), (NULL);
ANALYZE direct_scopes;
\set scope_union 'SELECT s.dim_id FROM direct_scopes s WHERE s.dim_id IS NOT NULL UNION SELECT dim_id FROM direct_scopes WHERE dim_id < 4'
CREATE TABLE item_maps (item text PRIMARY KEY, category text NOT NULL);
INSERT INTO item_maps VALUES ('a', 'group a'), ('b', 'group b');
CREATE TABLE item_facts (id int, dim_id int, day date, doc jsonb);
INSERT INTO item_facts
SELECT id, dim_id, date '2025-01-01' + id / 8193,
  CASE WHEN dim_id = 2 THEN '{"items": {}}'::jsonb ELSE jsonb_build_object('items', jsonb_build_array(
    jsonb_build_object('name', 'a', 'score', score), jsonb_build_object('name', 'unmapped', 'score', score % 10))) END
FROM facts;
CREATE INDEX item_facts_col ON item_facts USING sift_col (id, dim_id, day, doc)
  WITH (paths = 'doc.items[]{name astext, score int4}',
        scope = 'group_id: dim_id -> grp_dims(dim_id, group_id) using grp_dims_active max_multiplicity(3)');
VACUUM (FREEZE, ANALYZE) item_facts, item_maps;
\set fact_reader 'SELECT f.doc, d.info, %L::text AS period FROM item_facts f JOIN dim_scope d ON d.id = f.dim_id WHERE f.day = %L::date'
SELECT 'WITH dim_scope AS MATERIALIZED (' || :'body' || '), fact_rows AS (' ||
  format(:'fact_reader', 'a', '2025-01-01') || ' UNION ALL ' || format(:'fact_reader', 'b', '2025-01-02') || $sql$),
  mapped_items AS MATERIALIZED (
    SELECT period, mi.category, mi.name, mi.score FROM fact_rows f
    JOIN LATERAL (
      SELECT m.category, it.name, it.score
      FROM LATERAL (
        SELECT name, score FROM jsonb_to_recordset(f.doc -> 'items') AS i(name text, score int)
        WHERE score IS NOT NULL
      ) it
      LEFT JOIN LATERAL (SELECT category FROM item_maps WHERE item = it.name LIMIT 1) m ON true
    ) mi ON true
  )
  SELECT period, category, name, count(*), sum(score) FROM mapped_items GROUP BY 1, 2, 3
  UNION ALL SELECT period, category, NULL, count(*), sum(score) FROM mapped_items GROUP BY 1, 2
  UNION ALL SELECT period, NULL, NULL, count(*), sum(score) FROM mapped_items GROUP BY 1$sql$ AS item_query \gset

SELECT format($sql$dim_scope AS (%s AND d.id IN (%s)),
  peers AS (SELECT id, info FROM dim_scope WHERE id > 1),
  entities AS NOT MATERIALIZED (SELECT id, info FROM dim_scope UNION ALL SELECT id, info FROM peers)$sql$,
  :'body', :'scope_union') AS shared_dimension \gset
WITH cases(name, q, keep_dimension, routes) AS (VALUES
  ('fact-only nested lateral', :'item_query', false, 3),
  ('dimension-dependent nested lateral', replace(:'item_query', 'WHERE score IS NOT NULL',
    'WHERE score IS NOT NULL AND 1 / ((f.info ->> ''id'')::int - 1) > 0'), true, 0),
  ('shared dimension through UNION ALL', replace(replace(:'item_query',
    'dim_scope AS MATERIALIZED (' || :'body' || ')', :'shared_dimension'), 'JOIN dim_scope', 'JOIN entities'), false, 0)
)
SELECT name, cte_scan = keep_dimension AND (keep_dimension OR aggregate_scan) AND
       scope_routes = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 0 ELSE routes END AS plan_ok,
       same_result, result_state
FROM cases, LATERAL pg_temp.checked(q) ORDER BY name;
UPDATE item_facts SET doc = '{"items": [{"name": "a", "score": "bad"}]}' WHERE id = 40;
SELECT name, same_result, result_state
FROM (VALUES ('selected invalid item', :'item_query'),
             ('no selected dimensions', replace(:'item_query', 'group_id IN (1)', 'group_id IN (99)'))) v(name, q),
     LATERAL pg_temp.checked(q) ORDER BY name;
DROP TABLE item_facts, item_maps;

DROP INDEX dims_journal;
INSERT INTO dims VALUES (1000, 'outer match', 1);
\set correlated_cte 'WITH dim_scope AS (SELECT d.id FROM dims d WHERE d.id = t0.id AND d.id > 999) '
\set correlated_readers 'SELECT count(*) FROM facts f JOIN dim_scope d ON d.id = f.dim_id UNION ALL SELECT count(*) FROM dim_scope'
WITH cases(name, q) AS (VALUES
  ('lateral CTE, one level', 'SELECT t0.id, r.* FROM (VALUES (1), (1000)) t0(id)
    CROSS JOIN LATERAL (' || :'correlated_cte' || :'correlated_readers' || ') r'),
  ('scalar subquery, two levels', 'SELECT t0.id, (SELECT array_agg(n ORDER BY n) FROM ('
    || :'correlated_cte' || :'correlated_readers' || ') r(n)) FROM (VALUES (1), (1000)) t0(id)'),
  ('nested lateral CTE, three levels', 'SELECT t0.id, (SELECT array_agg(n ORDER BY n)
    FROM (SELECT r.* FROM (VALUES (1)) s(id) CROSS JOIN LATERAL ('
    || :'correlated_cte' || :'correlated_readers' || ') r) a(n)) FROM (VALUES (1), (1000)) t0(id)')
)
SELECT name, cte_scan, same_result, result_state FROM cases, LATERAL pg_temp.checked(q) ORDER BY name;
DELETE FROM dims WHERE id = 1000;

INSERT INTO dims SELECT g, 'label ' || g, 1 FROM generate_series(41, 2000) g;
INSERT INTO direct_scopes SELECT generate_series(6, 2000);
CREATE TABLE restricted_scopes (dim_id int);
ALTER TABLE restricted_scopes ENABLE ROW LEVEL SECURITY;
CREATE POLICY restricted_scopes_select ON restricted_scopes FOR SELECT USING (dim_id = 1);
VACUUM (FREEZE, ANALYZE) dims, direct_scopes, restricted_scopes;
\set scoped_query 'WITH dim_scope AS MATERIALIZED (SELECT d.*, jsonb_build_object(''id'', d.id, ''name'', d.name) AS info FROM dims d WHERE d.id IN (%s)) ' :join_query
WITH cases(name, members, keep_dimension) AS (VALUES
  ('UNION', :'scope_union', false),
  ('UNION ALL', replace(:'scope_union', 'UNION', 'UNION ALL'), false),
  ('INTERSECT', replace(:'scope_union', 'UNION', 'INTERSECT'), true),
  ('correlated UNION arm', :'scope_union' || ' AND dim_id = d.id', true),
  ('raising UNION arm', replace(:'scope_union', 'SELECT s.dim_id', 'SELECT 1 / (s.dim_id - 1)'), true),
  ('volatile UNION arm', :'scope_union' || ' AND random() < 2', true),
  ('parallel-restricted UNION arm', :'scope_union' || ' AND pg_backend_pid() > 0', true),
  ('RLS UNION arm', replace(:'scope_union', 'direct_scopes s', 'restricted_scopes s'), true)
)
SELECT name, cte_scan = keep_dimension AND (keep_dimension OR aggregate_scan) AND scope_routes = 0 AS plan_ok,
       same_result, result_state
FROM cases, LATERAL pg_temp.checked(format(:'scoped_query', members)) ORDER BY name;

CREATE FUNCTION pg_temp.foreign_scope(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
  kept bool;
BEGIN
  IF NOT EXISTS (SELECT FROM pg_available_extensions WHERE name = 'file_fdw') THEN RETURN true; END IF;
  CREATE EXTENSION file_fdw;
  CREATE SERVER scope_files FOREIGN DATA WRAPPER file_fdw;
  CREATE FOREIGN TABLE foreign_scopes (dim_id int) SERVER scope_files OPTIONS (filename '/dev/null');
  SELECT cte_scan AND same_result INTO kept FROM pg_temp.checked(q);
  DROP EXTENSION file_fdw CASCADE;
  RETURN kept;
END $$;
SELECT pg_temp.foreign_scope(format(:'scoped_query', replace(:'scope_union', 'direct_scopes s', 'foreign_scopes s')))
       AS foreign_arm_keeps_dimension;
DROP TABLE facts, grp_dims, dims, direct_scopes, restricted_scopes;
