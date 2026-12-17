\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.test_create_format1 = off;

CREATE SCHEMA pl_delvec;
SET search_path = pl_delvec, public;

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;

CREATE TABLE dim_group_members (
  gid int,
  entity_id int,
  PRIMARY KEY (gid, entity_id)
) WITH (autovacuum_enabled = false);
INSERT INTO dim_group_members SELECT i / 4 % 4, i FROM generate_series(0, 63) i;

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  kind text,
  tag text,
  code text,
  label_a text,
  label_b text,
  ids int[]
) WITH (autovacuum_enabled = false);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 8191) i;
CREATE UNIQUE INDEX rule_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  zone int,
  doc jsonb,
  inactive timestamp
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, i / 128,
       date '2010-01-01' + CASE WHEN i % 128 < 6 THEN 14 + (i % 128) / 2 * 10 + (i % 2) * 31 ELSE 100 + i % 128 END
         + CASE WHEN i >= 8155 THEN 365 ELSE 0 END,
       i % 3,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23), 'flag', 'x', 'val', i % 9),
         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 1), 'flag', 'y', 'val', i % 9 + 1),
         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 2), 'flag', 'z', 'val', i % 9 + 2)))
       || CASE WHEN i % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 8191) i;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, zone, doc, inactive)
  WITH (key_order = 'entity_id,event_date', time_slice = '1 year',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
        preagg = 'off');

SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ AS lookup \gset

CREATE INDEX monthly ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
  WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = flag, list_lookup = :'lookup', granularity = part)
  WHERE inactive IS NULL;

CREATE TABLE checks (
  ord int PRIMARY KEY,
  stage text NOT NULL,
  n int NOT NULL,
  diff int NOT NULL,
  stored_arms int NOT NULL,
  stored int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE FUNCTION probe(p_ord int, p_stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
    WITH chosen AS MATERIALIZED (
      SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
    ), active AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
      FROM facts f JOIN chosen e ON e.id = f.entity_id
      WHERE inactive IS NULL AND event_date BETWEEN '2010-01-01' AND '2010-01-31'
    ), expanded AS NOT MATERIALIZED (
      SELECT f.id, entity_id, slot,
             CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
             CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
             i.flag, i.val
      FROM active f
      CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
      LEFT JOIN LATERAL (
        SELECT label_a, label_b FROM dim_rules m
        WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL
          AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
          AND NOT jsonb_exists(doc, 'fixed')
        LIMIT 1
      ) r ON true
      WHERE i.val IS NOT NULL
    ), cells AS (
      SELECT id, entity_id, slot, a, b, avg(val) AS v,
             count(id) FILTER (WHERE flag = 'x') AS x,
             count(id) AS n
      FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    )
    SELECT slot, a, b, avg(v), sum(x) AS sx, sum(n) AS sn,
           count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
    FROM cells GROUP BY 1, 2, 3$q$;
  j jsonb;
  p jsonb;
  g jsonb;
  d int;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true),
          set_config('sift.enable_scan', 'off', true),
          set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
  IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "facts_col")') THEN
    RAISE EXCEPTION 'Reference accelerated at %', p_stage;
  END IF;

  PERFORM set_config('sift.enable_agg', 'on', true),
          set_config('sift.enable_scan', 'on', true),
          set_config('sift.enable_col_scan', 'on', true);
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON, SIFT) CREATE TEMP TABLE got AS ' || q INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE wanted EXCEPT ALL TABLE got)
    UNION ALL
    (TABLE got EXCEPT ALL TABLE wanted)
  ) x;

  p := j #> '{0,Plan}';
  g := p #> '{Sift,Granules}';
  INSERT INTO checks VALUES (
    p_ord,
    p_stage,
    (SELECT count(*) FROM got),
    d,
    coalesce((p ->> 'Stored Preaggregate Arms')::int, 0),
    coalesce((g ->> 'Answered From Stored Aggregates')::int, 0)
  );
  DROP TABLE wanted, got;
END $$;

-- Stage 1: clean
SELECT probe(1, 'clean') \g /dev/null

-- Stage 2 & 3: DELETE 1 -> sift.maintain() -> VACUUM -> read -> sift.maintain() -> read
DELETE FROM facts WHERE id = 512;
SELECT sift.maintain('monthly') \g /dev/null
VACUUM (FREEZE, ANALYZE) facts;
SELECT probe(2, 'after_vacuum') \g /dev/null
SELECT sift.maintain('monthly') \g /dev/null
SELECT probe(3, 'after_maintain') \g /dev/null

-- Stage 4: DELETE 1 -> VACUUM -> sift.maintain() -> read
DELETE FROM facts WHERE id = 514;
VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.maintain('monthly') \g /dev/null
SELECT probe(4, 'after_vac_maintain') \g /dev/null

SELECT stage,
       n > 0 AS has_rows,
       diff = 0 AS parity_ok,
       stored_arms >= 1 AS has_stored_arms,
       stored >= 1 AS has_stored_granules
FROM checks
ORDER BY ord;

DROP SCHEMA pl_delvec CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
