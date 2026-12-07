\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L', current_database(), current_user,
                                       current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)));
\ir test/common/sql/agg/base.sql
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 10;
SET cpu_tuple_cost = 1;
SET seq_page_cost = 20;
SET random_page_cost = 80;
SET enable_parallel_hash = off;
SET enable_nestloop = off;
SET enable_mergejoin = off;
SET parallel_leader_participation = off;
SET synchronize_seqscans = off;
SET plan_cache_mode = force_generic_plan;
SET join_collapse_limit = 1;

CREATE TABLE rating_members (id int PRIMARY KEY) WITH (parallel_workers = 0, autovacuum_enabled = false);
INSERT INTO rating_members VALUES (1);
CREATE TABLE rating_facts (id int, member_id int, day date, metrics jsonb, padding text STORAGE PLAIN)
WITH (parallel_workers = 2, autovacuum_enabled = false);
INSERT INTO rating_facts
SELECT i, i, date '2025-01-01', jsonb_build_object('overall', 10, 'other', 3), repeat('x', 5000)
FROM generate_series(1, 702) i;
CREATE INDEX rating_facts_sift ON rating_facts USING sift_col (id, member_id, day, metrics)
WITH (key_order = 'member_id, day', paths = 'metrics.* float8');
ANALYZE rating_facts, rating_members;

SELECT $q$
  SELECT p.period, e.key, count(*)
  FROM rating_facts f
  JOIN rating_members m ON m.id = f.member_id
  JOIN (VALUES ('cur', daterange('2025-01-01', '2026-01-01')),
               ('prev', daterange('2024-01-01', '2025-01-01'))) p(period, days) ON f.day <@ p.days
  CROSS JOIN LATERAL jsonb_each(f.metrics) e
  WHERE CAST((f.metrics ->> 'overall') AS float) = 10
  GROUP BY 1, 2
$q$ AS q \gset

CREATE FUNCTION pg_temp.plan_source(statement text, do_analyze bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  EXECUTE format('EXPLAIN (ANALYZE %s, FORMAT JSON) EXECUTE %I', CASE WHEN do_analyze THEN 'true' ELSE 'false' END, statement) INTO j;
  RETURN CASE WHEN jsonb_path_exists(j, 'lax $.**."Aggregate Source" ? (@ == "PostgreSQL")') THEN 'PostgreSQL fallback'
              WHEN jsonb_path_exists(j, 'lax $.**."Custom Plan Provider" ? (@ == "Sift Two-Level Aggregate")') THEN 'Sift Two-Level Aggregate'
              WHEN jsonb_path_exists(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') AND
                   jsonb_path_exists(j, 'lax $.**."Node Type" ? (@ == "Limit")') THEN 'Sift Aggregate with keyed lookup'
              WHEN jsonb_path_exists(j, 'lax $.**."Custom Plan Provider" ? (@ == "Sift Aggregate")') THEN 'Sift Aggregate'
              WHEN jsonb_path_exists(j, 'lax $.** ? (@."Node Type" == "Hash Join" && @."Parallel Aware" == false
                 && @.Plans[0]."Relation Name" == "rating_facts" && @.Plans[0]."Parallel Aware" == true)') THEN 'PostgreSQL parallel hash'
              ELSE 'PostgreSQL plan' END;
EXCEPTION WHEN OTHERS THEN RETURN 'ERR ' || SQLSTATE || ' ' || SQLERRM;
END $$;

CREATE FUNCTION pg_temp.plan_matches(statement text, do_analyze bool, format1 text, format2 text)
RETURNS bool LANGUAGE sql AS $$
  SELECT pg_temp.plan_source(statement, do_analyze)
         = CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN format1 ELSE format2 END
$$;

CREATE FUNCTION pg_temp.rating_rows(statement text) RETURNS TABLE (period text, key text, n bigint) LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY EXECUTE format('EXECUTE %I', statement);
END $$;

SET max_parallel_workers_per_gather = 0;
PREPARE ratings_serial AS :q;
SELECT pg_temp.plan_matches('ratings_serial', false, 'PostgreSQL plan', 'Sift Aggregate') AS serial_plan;
SELECT runq(:'q', false) = runq(:'q', true) AS serial_clean_parity;

SET max_parallel_workers_per_gather = 2;
SET sift.enable_agg = off;
PREPARE ratings_native AS :q;
SELECT pg_temp.plan_source('ratings_native', false);
SET sift.enable_agg = on;
PREPARE ratings_parallel AS :q;
SELECT pg_temp.plan_matches('ratings_parallel', false, 'PostgreSQL parallel hash', 'Sift Aggregate') AS parallel_plan,
       pg_temp.plan_matches('ratings_parallel', true, 'PostgreSQL parallel hash', 'Sift Aggregate') AS parallel_execution;
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;
SELECT runq(:'q', false) = runq(:'q', true) AS clean_parity;

DELETE FROM rating_members;
SELECT pg_temp.plan_matches('ratings_parallel', true, 'PostgreSQL parallel hash', 'Sift Aggregate') AS empty_join_plan;
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;

SELECT dblink_exec('writer', $$INSERT INTO rating_facts VALUES (703, 1, date '2025-01-01', '{"overall":"10"}', '')$$);
SET max_parallel_workers_per_gather = 0;
SELECT pg_temp.plan_matches('ratings_serial', true, 'PostgreSQL plan', 'PostgreSQL fallback') AS serial_dirty_plan;
SET max_parallel_workers_per_gather = 2;
SELECT pg_temp.plan_matches('ratings_parallel', true, 'PostgreSQL parallel hash', 'PostgreSQL fallback') AS parallel_dirty_plan;
LOAD 'auto_explain';
BEGIN;
SET LOCAL auto_explain.log_min_duration = 0;
SET LOCAL auto_explain.log_analyze = off;
EXECUTE ratings_serial;
ROLLBACK;

INSERT INTO rating_members VALUES (1);
SELECT * FROM pg_temp.rating_rows('ratings_parallel') ORDER BY period, key;
DELETE FROM rating_members;

UPDATE rating_facts SET metrics = '{"overall":"bad"}' WHERE id <> 1;
SET max_parallel_workers_per_gather = 0;
SELECT pg_temp.plan_matches('ratings_serial', true, 'PostgreSQL plan', 'PostgreSQL fallback') AS serial_dirty_plan,
       runq(:'q', false) AS postgres;

DELETE FROM rating_facts WHERE id = 1;
INSERT INTO rating_facts VALUES (704, 1, date '2025-01-01', '{"overall":"bad"}', '');
SET max_parallel_workers_per_gather = 2;
SELECT left(pg_temp.plan_source('ratings_native', true), 9) AS postgres,
       pg_temp.plan_source('ratings_parallel', true) = pg_temp.plan_source('ratings_native', true) AS exact_error;
INSERT INTO rating_members VALUES (1);
SELECT left(pg_temp.plan_source('ratings_native', true), 9) AS postgres,
       pg_temp.plan_source('ratings_parallel', true) = pg_temp.plan_source('ratings_native', true) AS exact_error;

REINDEX INDEX rating_facts_sift;
SELECT pushed(:'q') AS dirty_path_pushed;

DEALLOCATE ratings_native;
DEALLOCATE ratings_serial;
DEALLOCATE ratings_parallel;
RESET join_collapse_limit;

SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
TRUNCATE rating_facts, rating_members;
INSERT INTO rating_facts
SELECT i, i, date '2025-01-01', '{"overall":0,"negative":-1,"large":1e308}', ''
FROM generate_series(1, 50) i;
REINDEX INDEX rating_facts_sift;
INSERT INTO rating_members VALUES (1), (2);
ANALYZE rating_facts, rating_members;
DELETE FROM rating_members;

SELECT name, left(runq(statement, false), 9) AS postgres, runq(statement, true) = runq(statement, false) AS same
FROM (VALUES (1, 'division', $$1.0 / (f.metrics->>'overall')::float8 = 0.5$$),
             (2, 'sqrt', $$sqrt((f.metrics->>'negative')::float8) > 0$$),
             (3, 'overflow', $$(f.metrics->>'large')::float8 * 10.0 > 0$$)) AS t(n, name, filter)
CROSS JOIN LATERAL (SELECT replace(:'q', $$CAST((f.metrics ->> 'overall') AS float) = 10$$, filter) AS statement) q
ORDER BY n;

DROP TABLE rating_facts, rating_members;

RESET enable_nestloop;
RESET enable_mergejoin;
RESET cpu_tuple_cost;
RESET random_page_cost;
RESET seq_page_cost;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE facts(id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamptz, metrics jsonb, doc jsonb);
CREATE TABLE entities(id int PRIMARY KEY, kind text);
CREATE TABLE members(entity_id int, group_id int, deleted_at timestamptz);
CREATE TABLE mapping(scope_ids int[], kind text, cat text, sub text, dst_cat text, dst_sub text);
CREATE UNIQUE INDEX mapping_key ON mapping(kind, cat, sub, coalesce(scope_ids, '{}'::int[]));
INSERT INTO entities SELECT i, 'a' FROM generate_series(1,20) i;
INSERT INTO members SELECT i,1,NULL FROM generate_series(1,20) i;
INSERT INTO mapping VALUES (NULL,'a','b','c','d','e');
INSERT INTO mapping SELECT NULL, 'a', 'b' || i, 'c', 'd', 'e' FROM generate_series(1, 10000) i;
INSERT INTO facts
SELECT i, i % 20 + 1, '2025-01-01', NULL, '{"overall":10}', '{"items":[{"cat":"b","sub":"c","score":2}]}'
FROM generate_series(1, 1000) i;
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, deleted_at, metrics, doc)
WITH (paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}');
ANALYZE facts, entities, members, mapping;
SELECT $q$
SELECT f.id, CASE WHEN jsonb_exists(f.doc, 'mapped') THEN o.cat ELSE rm.dst_cat END AS cat, min(o.score) AS score
FROM facts f
JOIN entities e ON e.id = f.entity_id
JOIN members gm ON gm.entity_id = e.id AND gm.group_id = 1 AND gm.deleted_at IS NULL
JOIN (VALUES (daterange('2024-01-01', '2025-12-31', '[]'))) per(days) ON f.event_date <@ per.days
CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS o(cat text, sub text, pol text, score float8)
LEFT JOIN LATERAL (
  SELECT lm.dst_cat, lm.dst_sub FROM mapping lm
  WHERE COALESCE(lm.scope_ids, '{}'::int[]) = '{}'::int[] AND lm.dst_cat IS NOT NULL
    AND lm.kind = e.kind AND lm.cat = o.cat AND lm.sub = o.sub AND NOT jsonb_exists(f.doc, 'mapped')
  LIMIT 1
) rm ON true
WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2024-01-01' AND '2025-12-31'
  AND CAST(f.metrics->>'overall' AS float8) = 10 AND o.score IS NOT NULL
GROUP BY 1,2
$q$ AS arm \gset
SELECT format('SELECT cat, min(score) AS score FROM (%s UNION ALL %s) a GROUP BY cat', :'arm', :'arm') AS two \gset

CREATE FUNCTION pg_temp.rows_of(statement text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r record;
DECLARE rows jsonb := '[]';
BEGIN
  FOR r IN EXECUTE format('EXECUTE %I', statement) LOOP
    rows := rows || to_jsonb(r);
  END LOOP;
  RETURN (SELECT coalesce(jsonb_agg(row ORDER BY row), '[]') FROM jsonb_array_elements(rows) AS t(row));
EXCEPTION WHEN OTHERS THEN RETURN to_jsonb(SQLSTATE || ' ' || SQLERRM);
END $$;

SET sift.enable_agg = off;
PREPARE native_arm AS :arm;
PREPARE native_two AS :two;
SELECT pg_temp.plan_source('native_arm', false), pg_temp.plan_source('native_two', false);
SET sift.enable_agg = on;
PREPARE sift_arm AS :arm;
PREPARE sift_two AS :two;
SELECT pg_temp.plan_matches('sift_arm', false, 'PostgreSQL plan', 'Sift Aggregate with keyed lookup') AS single_plan,
       pg_temp.plan_matches('sift_two', false, 'PostgreSQL plan', 'Sift Two-Level Aggregate') AS two_plan;
SELECT pg_temp.rows_of('sift_arm') = pg_temp.rows_of('native_arm') AS single_clean,
       pg_temp.rows_of('sift_two') = pg_temp.rows_of('native_two') AS two_clean,
       pg_temp.rows_of('sift_two') AS two_rows;

SELECT dblink_exec('writer', $$INSERT INTO facts VALUES
  (1001, 1, '2025-01-01', NULL, '{"overall":"10"}', '{"items":[{"cat":"b","sub":"c","score":1}]}')$$);
SELECT pg_temp.plan_matches('sift_arm', true, 'PostgreSQL plan', 'PostgreSQL fallback') AS single_dirty_plan,
       pg_temp.plan_matches('sift_two', true, 'PostgreSQL plan', 'Sift Two-Level Aggregate') AS two_dirty_plan;
SELECT pg_temp.rows_of('sift_arm') = pg_temp.rows_of('native_arm') AS single_fallback,
       pg_temp.rows_of('sift_two') = pg_temp.rows_of('native_two') AS two_fallback,
       pg_temp.rows_of('sift_two') AS two_rows;

SELECT dblink_exec('writer', $$UPDATE facts SET metrics = '{"overall":"bad"}' WHERE id = 1001$$);
SELECT pg_temp.rows_of('sift_arm') = pg_temp.rows_of('native_arm') AS single_error,
       pg_temp.rows_of('sift_two') = pg_temp.rows_of('native_two') AS two_error,
       pg_temp.rows_of('sift_two') AS error;

DEALLOCATE native_arm;
DEALLOCATE native_two;
DEALLOCATE sift_arm;
DEALLOCATE sift_two;
DROP TABLE facts, entities, members, mapping;
CREATE FUNCTION pg_temp.native_join(statement text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || statement INTO plan;
  RETURN (SELECT concat(CASE WHEN (j->>'Parallel Aware')::bool THEN 'Parallel ' END,
                        split_part(j->>'Node Type', ' ', 1), ' ', j->>'Join Type', ' Join')
          FROM jsonb_path_query_first(plan, 'lax $.** ? (exists(@."Join Type"))') j);
END $$;

BEGIN;
SET LOCAL sift.agg_force = on;
SET LOCAL join_collapse_limit = 1;
SET LOCAL enable_nestloop = off;
CREATE TABLE empty_read_fact(k int, j int, x float8);
INSERT INTO empty_read_fact SELECT i, i, CASE WHEN i = 1 THEN 2 ELSE 0 END FROM generate_series(1, 50) i;
CREATE INDEX empty_read_idx ON empty_read_fact USING sift_col(k, j, x);
CREATE TABLE empty_read_m1(k int, j int);
CREATE TABLE empty_read_m2(j int);
INSERT INTO empty_read_m1 SELECT i, i FROM generate_series(1, 5000) i;
INSERT INTO empty_read_m2 VALUES (5001), (5002);
ANALYZE empty_read_fact, empty_read_m1, empty_read_m2;

SELECT $q$SELECT count(*) FROM (empty_read_m1 a JOIN empty_read_m2 b ON a.j = b.j)
JOIN empty_read_fact f ON f.k = a.k WHERE 1.0 / f.x = 0.5$q$ AS disjoint \gset

SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = on;
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :disjoint;
SELECT runq(:'disjoint', false) AS postgres, runq(:'disjoint', true) AS sift;

SET LOCAL enable_hashjoin = on;
SET LOCAL enable_mergejoin = off;
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :disjoint;
SELECT runq(:'disjoint', false) AS postgres, runq(:'disjoint', true) AS sift;

TRUNCATE empty_read_m2;
INSERT INTO empty_read_m2 VALUES (NULL);
ANALYZE empty_read_m2;
SELECT $q$SELECT count(*) FROM empty_read_m2 b JOIN (empty_read_fact f JOIN empty_read_m1 a ON f.k = a.k)
ON f.j = b.j WHERE 1.0 / f.x = 0.5$q$ AS null_only \gset

SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = on;
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :null_only;
SELECT runq(:'null_only', false) AS postgres, runq(:'null_only', true) AS sift;

SELECT $q$SELECT count(*) AS preserved, count(f.k) AS matched
FROM empty_read_m2 b LEFT JOIN empty_read_fact f ON f.j = b.j AND 1.0 / f.x = 0.5$q$ AS preserved_null_only \gset
SET LOCAL sift.enable_agg = off;
EXPLAIN (COSTS OFF) :preserved_null_only;
SELECT pushed(:'preserved_null_only') AS sift_plan,
       runq(:'preserved_null_only', false) AS postgres, runq(:'preserved_null_only', true) AS sift;
CREATE TABLE preserved_col(j int, x float8, items jsonb);
CREATE TABLE preserved_table(LIKE preserved_col) USING sift_table;
INSERT INTO preserved_col SELECT i, 0, '[{"value":1}]' FROM generate_series(1, 512) i;
INSERT INTO preserved_table SELECT * FROM preserved_col;
CREATE INDEX preserved_idx ON preserved_col USING sift_col(j, x, items) WITH (paths = 'items[]{value float8}');
ANALYZE preserved_col, preserved_table;

SET LOCAL enable_mergejoin = off;
SET LOCAL enable_hashjoin = on;
SELECT $q$SELECT b.j, count(*) AS preserved, count(f.j) AS matched
FROM empty_read_m2 b LEFT JOIN %I f ON f.j = b.j AND 1.0 / f.x = 0.5 GROUP BY b.j$q$ AS preserved_hash \gset
SELECT fact, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('preserved_col'), ('preserved_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(:'preserved_hash', fact) AS q) AS query
ORDER BY fact;

CREATE TABLE probe_dim(id int);
CREATE TABLE probe_col(id int, denom int, txt text);
CREATE TABLE probe_table(LIKE probe_col) USING sift_table;
INSERT INTO probe_dim VALUES (NULL);
INSERT INTO probe_col SELECT i, i - 1, CASE WHEN i = 1 THEN 'bad' ELSE i::text END FROM generate_series(1, 512) i;
INSERT INTO probe_table SELECT * FROM probe_col;
CREATE INDEX probe_col_idx ON probe_col USING sift_col(id, denom, txt);
ANALYZE probe_dim, probe_col, probe_table;

SELECT $q$SELECT m.id, count(f.id) FROM probe_dim m
LEFT JOIN %I f ON (1000 / f.denom) = m.id GROUP BY m.id$q$ AS preserved_probe \gset
SELECT fact, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(:'preserved_probe', fact) AS q) AS query
ORDER BY fact;

SELECT name, fact, probe, pg_temp.native_join(q) AS native_join,
       left(runq(q, false), 9) AS postgres, left(runq(q, true), 9) AS sift
FROM (VALUES ('right', $q$SELECT m.id, count(f.id) FROM %I f RIGHT JOIN probe_dim m ON %s = m.id GROUP BY m.id$q$),
             ('not exists', $q$SELECT m.id, count(*) FROM probe_dim m WHERE NOT EXISTS
                              (SELECT FROM %I f WHERE %s = m.id) GROUP BY m.id$q$),
             ('left anti', $q$SELECT m.id, count(*) FROM probe_dim m LEFT JOIN %I f ON %s = m.id
                              WHERE %s IS NULL GROUP BY m.id$q$)) AS joins(name, statement)
CROSS JOIN (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN (VALUES ('division', '1000 / f.denom', 'f.denom'), ('cast', 'f.txt::int4', 'f.txt')) AS probes(probe, expr, col)
CROSS JOIN LATERAL (SELECT format(statement, fact, expr, col) AS q) AS query
ORDER BY name, fact, probe;

SET LOCAL enable_hashjoin = off;
SET LOCAL enable_nestloop = on;
SELECT fact, probe, pg_temp.native_join(q) AS native_join,
       left(runq(q, false), 9) AS postgres, left(runq(q, true), 9) AS sift
FROM (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN (VALUES ('division', '1000 / f.denom'), ('cast', 'f.txt::int4')) AS probes(probe, expr)
CROSS JOIN LATERAL (SELECT format(replace(:'preserved_probe', '(1000 / f.denom)', expr), fact) AS q) AS query
ORDER BY fact, probe;
SET LOCAL enable_hashjoin = on;
SET LOCAL enable_nestloop = off;

SAVEPOINT parallel_probe;
SET LOCAL max_parallel_workers_per_gather = 2;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL enable_parallel_hash = on;
ALTER TABLE probe_dim SET (parallel_workers = 2);
ALTER TABLE probe_col SET (parallel_workers = 2);
ALTER TABLE probe_table SET (parallel_workers = 2);
SELECT name, fact, probe, pg_temp.native_join(q) AS native_join,
       left(runq(q, false), 9) AS postgres, left(runq(q, true), 9) AS sift
FROM (VALUES ('left', :'preserved_probe'),
             ('anti', $q$SELECT m.id, count(*) FROM probe_dim m WHERE NOT EXISTS
                         (SELECT FROM %I f WHERE (1000 / f.denom) = m.id) GROUP BY m.id$q$)) AS joins(name, statement)
CROSS JOIN (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN (VALUES ('division', '1000 / f.denom'), ('cast', 'f.txt::int4')) AS probes(probe, expr)
CROSS JOIN LATERAL (SELECT format(replace(statement, '(1000 / f.denom)', expr), fact) AS q) AS query
ORDER BY name, fact, probe;
ROLLBACK TO parallel_probe;
RELEASE parallel_probe;

DELETE FROM probe_dim;
SELECT fact, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(:'preserved_probe', fact) AS q) AS query
ORDER BY fact;

INSERT INTO probe_dim SELECT NULL FROM generate_series(1, 5000);
ANALYZE probe_dim;
SELECT fact, probe, pg_temp.native_join(q) AS native_join,
       left(runq(q, false), 9) AS postgres, left(runq(q, true), 9) AS sift
FROM (VALUES ('probe_col'), ('probe_table')) AS facts(fact)
CROSS JOIN (VALUES ('division', '1000 / f.denom'), ('cast', 'f.txt::int4')) AS probes(probe, expr)
CROSS JOIN LATERAL (SELECT format($q$SELECT m.id, count(*) FROM probe_dim m WHERE NOT EXISTS
                                 (SELECT FROM %I f WHERE %s = m.id) GROUP BY m.id$q$, fact, expr) AS q) AS query
ORDER BY fact, probe;

INSERT INTO empty_read_m2 SELECT NULL FROM generate_series(2, 5000);
CREATE INDEX empty_read_m2_key ON empty_read_m2(j);
ANALYZE empty_read_m2;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = on;
SELECT $q$SELECT b.j, count(*) AS preserved, count(e.value) AS matched
FROM empty_read_m2 b LEFT JOIN (%I f CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(value float8))
ON f.j = b.j AND 1.0 / f.x = 0.5 GROUP BY b.j$q$ AS preserved_unnest \gset
SELECT fact, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('preserved_col'), ('preserved_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(:'preserved_unnest', fact) AS q) AS query
ORDER BY fact;

SELECT kind, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('left', :'preserved_hash'),
             ('right', $q$SELECT b.j, count(*) AS preserved, count(f.j) AS matched
FROM %I f RIGHT JOIN empty_read_m2 b ON f.j = b.j AND 1.0 / f.x = 0.5 GROUP BY b.j$q$),
             ('anti', replace(:'preserved_hash', 'GROUP BY', 'WHERE f.j IS NULL GROUP BY'))) AS joins(kind, statement)
CROSS JOIN LATERAL (SELECT format(statement, 'preserved_col') AS q) AS query
ORDER BY kind;

TRUNCATE empty_read_m2;
INSERT INTO empty_read_m2 VALUES (NULL);
ANALYZE empty_read_m2;
UPDATE preserved_col SET items = '7';
UPDATE preserved_table SET items = '7';
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_hashjoin = on;
SELECT fact, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('preserved_col'), ('preserved_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(replace(:'preserved_unnest', ' AND 1.0 / f.x = 0.5', ''), fact) AS q) AS query
ORDER BY fact;
TRUNCATE empty_read_m2;
INSERT INTO empty_read_m2 SELECT i FROM generate_series(1, 250) i;
ANALYZE empty_read_m2;
UPDATE empty_read_m2 SET j = NULL;
INSERT INTO preserved_col SELECT i, 0, '7' FROM generate_series(513, 12000) i;
INSERT INTO preserved_table SELECT i, 0, '7' FROM generate_series(513, 12000) i;
ANALYZE preserved_col, preserved_table;
SET LOCAL enable_mergejoin = on;
SELECT fact, pg_temp.native_join(q) AS unordered_join, pg_temp.native_join(q || ' ORDER BY b.j') AS ordered_join,
       pushed(q || ' ORDER BY b.j') AS sift_plan,
       runq(q || ' ORDER BY b.j', false) AS postgres, runq(q || ' ORDER BY b.j', true) AS sift
FROM (VALUES ('preserved_col'), ('preserved_table')) AS facts(fact)
CROSS JOIN LATERAL (SELECT format(:'preserved_hash', fact) AS q) AS query
ORDER BY fact;

CREATE INDEX preserved_col_j ON preserved_col(j);
ALTER TABLE preserved_col ADD COLUMN obj jsonb DEFAULT '7';
CREATE INDEX preserved_obj_idx ON preserved_col USING sift_col(j, obj) WITH (paths = 'obj.* float8');
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_nestloop = on;
SELECT kind, pg_temp.native_join(q) AS native_join, pushed(q) AS sift_plan,
       runq(q, false) AS postgres, runq(q, true) AS sift
FROM (VALUES ('recordset', 'value', 'jsonb_to_recordset(f.items) AS e(value float8)'),
             ('each', 'key', 'jsonb_each(f.obj) AS e')) AS unnests(kind, field, srf)
CROSS JOIN LATERAL (SELECT format($q$SELECT b.j, count(*) AS preserved, count(e.%I) AS matched
FROM empty_read_m2 b LEFT JOIN (preserved_col f CROSS JOIN LATERAL %s) ON f.j = b.j GROUP BY b.j$q$, field, srf) AS q) AS query
ORDER BY kind;
ROLLBACK;

BEGIN;
RESET ALL;
SET LOCAL client_min_messages = warning;
CREATE TABLE fact_arr(id int4, dim_id int4, arr int4[]);
INSERT INTO fact_arr SELECT i, (i % 500) + 1, CASE WHEN i = 20000 THEN ARRAY[0] ELSE ARRAY[2] END
FROM generate_series(1, 20000) i;
CREATE INDEX fact_arr_sift ON fact_arr USING sift_col(id, dim_id, arr);
CREATE INDEX fact_arr_dim_bt ON fact_arr(dim_id);
ANALYZE fact_arr;
CREATE TABLE dim_50(id int4, grp int4);
INSERT INTO dim_50 SELECT i, i % 5 FROM generate_series(1, 50) i;
ANALYZE dim_50;
UPDATE dim_50 SET id = NULL;
SELECT $q$SELECT m.id, count(*) AS preserved, count(s.u) AS matched
FROM dim_50 m
LEFT JOIN (SELECT f.dim_id, u FROM fact_arr f CROSS JOIN LATERAL unnest(f.arr) AS u WHERE 1.0 / u = 0.5) s ON s.dim_id = m.id
GROUP BY m.id$q$ AS filtered_elem \gset
SELECT runq(:'filtered_elem', false) AS postgres, runq(:'filtered_elem', true) AS sift;

CREATE FUNCTION pg_temp.direct_outcome(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  PERFORM set_config('sift.enable_agg', agg::text, true);
  EXECUTE q INTO STRICT r;
  RETURN r::text;
EXCEPTION WHEN division_by_zero THEN RETURN SQLSTATE;
END $$;

CREATE TABLE lateral_filter_dim(j int);
INSERT INTO lateral_filter_dim SELECT NULL FROM generate_series(1, 250);
CREATE INDEX ON lateral_filter_dim(j);
CREATE TABLE lateral_filter_col(j int, x float8, arr int[], items jsonb, obj jsonb);
CREATE TABLE lateral_filter_table(LIKE lateral_filter_col) USING sift_table;
INSERT INTO lateral_filter_col SELECT i, 0, ARRAY[0, 2], '[{"value": 0}, {"value": 2}]', '{"first": 0, "second": 2}'
FROM generate_series(1, 512) i;
INSERT INTO lateral_filter_table SELECT * FROM lateral_filter_col;
CREATE INDEX lateral_filter_idx ON lateral_filter_col USING sift_col(j, x, arr, items, obj)
WITH (paths = 'items[]{value float8}, obj.* float8');
ANALYZE lateral_filter_dim, lateral_filter_col, lateral_filter_table;

SELECT $q$(SELECT f.j FROM %I f %s WHERE 1.0 / (%s) = 0.5) p$q$ AS filtered,
       $q$SELECT m.j, count(*) AS preserved, count(p.j) AS matched FROM %s ON p.j = m.j GROUP BY m.j$q$ AS grouped \gset
CREATE TEMP VIEW lateral_filter_cases AS
SELECT fact, kind, format(:'filtered', fact, srf, divisor) AS input
FROM (VALUES ('lateral_filter_col'), ('lateral_filter_table')) AS facts(fact)
CROSS JOIN (VALUES ('plain', 'f.x', ''),
                   ('array', 'e.value + f.x', 'CROSS JOIN LATERAL unnest(f.arr) AS e(value)'),
                   ('recordset', 'e.value + f.x', 'CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(value float8)'),
                   ('each', 'e.value::float8 + f.x', 'CROSS JOIN LATERAL jsonb_each(f.obj) AS e')) AS inputs(kind, divisor, srf);

-- With default planner settings, sorting the result can change whether the nullable side is read.
SELECT fact, ordered, pg_temp.native_join(q) AS native_join, NOT pushed(q) AS falls_back,
       pg_temp.direct_outcome(q, false) AS postgres, pg_temp.direct_outcome(q, true) AS sift
FROM lateral_filter_cases
CROSS JOIN (VALUES (false), (true)) AS orders(ordered)
CROSS JOIN LATERAL (SELECT format(:'grouped', 'lateral_filter_dim m LEFT JOIN ' || input) ||
                     CASE WHEN ordered THEN ' ORDER BY m.j' ELSE '' END AS q) AS query
WHERE kind = 'recordset'
ORDER BY fact, ordered;

CREATE INDEX ON lateral_filter_col(j);
CREATE INDEX ON lateral_filter_table(j);
INSERT INTO lateral_filter_col SELECT i, 0, ARRAY[0, 2], '[{"value": 0}, {"value": 2}]', '{"first": 0, "second": 2}'
FROM generate_series(513, 50000) i;
INSERT INTO lateral_filter_table SELECT * FROM lateral_filter_col WHERE j >= 513;
ANALYZE lateral_filter_col, lateral_filter_table;
SELECT fact, kind, pg_temp.native_join(q) IN ('Merge Left Join', 'Nested Left Join') AS skips_nullable,
       NOT pushed(q) AS falls_back,
       pg_temp.direct_outcome(q, false) AS postgres, pg_temp.direct_outcome(q, true) AS sift
FROM lateral_filter_cases
CROSS JOIN LATERAL (SELECT format(:'grouped', 'lateral_filter_dim m LEFT JOIN ' || input) || ' ORDER BY m.j' AS q) AS query
ORDER BY fact, kind;

SET LOCAL sift.agg_force = on;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_nestloop = off;
SELECT fact, kind, direction, NOT pushed(q) AS falls_back,
       pg_temp.direct_outcome(q, false) AS postgres, pg_temp.direct_outcome(q, true) AS sift
FROM lateral_filter_cases
CROSS JOIN LATERAL (VALUES ('left', 'lateral_filter_dim m LEFT JOIN ' || input),
                           ('right', input || ' RIGHT JOIN lateral_filter_dim m')) AS joins(direction, join_sql)
CROSS JOIN LATERAL (SELECT format(:'grouped', join_sql) AS q) AS query
WHERE kind <> 'plain'
ORDER BY fact, kind, direction;
ROLLBACK;

SELECT dblink_disconnect('writer');
DROP EXTENSION dblink;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
DROP EXTENSION pg_sift;
