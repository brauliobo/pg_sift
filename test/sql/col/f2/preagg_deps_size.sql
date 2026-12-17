\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA preagg_deps_size;
SET search_path = preagg_deps_size, public;

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 32) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO dim_rules
SELECT
  i,
  NULL::int[],
  'k' || (i % 4),
  'verbose_rule_tag_namespace_' || lpad(((i / 4) % 64)::text, 4, '0'),
  'verbose_rule_code_identifier_' || lpad(((i / 256) % 64)::text, 4, '0'),
  'lbl' || ((i / 4) % 4),
  'bnd' || ((i / 256) % 8)
FROM generate_series(1, 16384) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
  ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
  ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
  i,
  1 + (i % 32),
  date '2025-01-01' + ((i * 5) % 180),
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object(
        'tag', 'verbose_rule_tag_namespace_' || lpad(((i * 7 + i / 32) % 64)::text, 4, '0'),
        'code', 'verbose_rule_code_identifier_' || lpad(((i * 13 + i / 64) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 3 = 0 THEN 'x' WHEN i % 3 = 1 THEN 'y' ELSE 'z' END,
        'val', (5 + (i % 6))::float8
      ),
      jsonb_build_object(
        'tag', 'verbose_rule_tag_namespace_' || lpad(((i * 11 + i / 16) % 64)::text, 4, '0'),
        'code', 'verbose_rule_code_identifier_' || lpad(((i * 17 + i / 48) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END,
        'val', (4 + ((i + 1) % 7))::float8
      )
    )
  )
FROM generate_series(1, 16384) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
  );

-- Build a legacy 2.3 (verbatim DEPS v1) index first to verify read/refresh compatibility.
SET sift.format_version = '2.3';
CREATE INDEX facts_lbl_preagg_v23 ON facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
  WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = label,
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
    granularity = part
  ) WHERE inactive IS NULL;

-- Build the current 2.4 (pooled + compressed DEPS) index.
RESET sift.format_version;
CREATE INDEX facts_lbl_preagg ON facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
  WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = label,
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
    granularity = part
  ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

-- Verify structural integrity of both old-layout and new-layout indexes.
SELECT (SELECT count(*) FROM sift.check('facts_lbl_preagg_v23')) AS problems_v23,
       (SELECT count(*) FROM sift.check('facts_lbl_preagg')) AS problems_v24;

-- Verify DEPS pooling + compression keeps preagg_bytes compact vs legacy verbatim DEPS.
SELECT sum(preagg_bytes) <= 220000 AS compact_deps_v24
FROM sift.parts('facts_lbl_preagg');

SELECT (SELECT sum(preagg_bytes) FROM sift.parts('facts_lbl_preagg')) * 5
     < (SELECT sum(preagg_bytes) FROM sift.parts('facts_lbl_preagg_v23'))
  AS v24_much_smaller_than_v23;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
WITH chosen AS MATERIALIZED (
  SELECT id, kind FROM dim_entity WHERE id <= 16
),
expanded AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         i.flag, i.val
  FROM facts f JOIN chosen e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
  LEFT JOIN LATERAL (
    SELECT m.label FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
      AND m.label IS NOT NULL AND m.kind = e.kind AND m.tag = i.tag AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-05-01' AND date '2025-05-31'
    AND i.val IS NOT NULL
),
cells AS (
  SELECT id, entity_id, label, avg(val) AS v, count(id) AS n
  FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3
)
SELECT label, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
FROM cells GROUP BY 1 ORDER BY 1
$q$;
$fn$;

CREATE FUNCTION pg_temp.check_parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
  SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE ref_out ON COMMIT DROP AS ' || pg_temp.target_sql();
  SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE sift_out ON COMMIT DROP AS ' || pg_temp.target_sql();
  SELECT count(*) INTO d FROM (
    (TABLE ref_out EXCEPT ALL TABLE sift_out) UNION ALL (TABLE sift_out EXCEPT ALL TABLE ref_out)
  ) x;
  DROP TABLE ref_out, sift_out;
  RETURN d;
END$$;

-- Exact parity on initial build.
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.check_parity() AS init_parity_diff;
COMMIT;

-- Update a rule and verify incremental refresh works on BOTH old-layout (v23) and pooled (v24) indexes.
UPDATE dim_rules
SET label = 'lbl_updated'
WHERE kind = 'k0'
  AND tag = 'verbose_rule_tag_namespace_0000'
  AND code = 'verbose_rule_code_identifier_0000';

SELECT sift.maintain('facts_lbl_preagg_v23') \g /dev/null
SELECT sift.maintain('facts_lbl_preagg') \g /dev/null

SELECT (SELECT count(*) FROM sift.check('facts_lbl_preagg_v23')) AS problems_v23_after,
       (SELECT count(*) FROM sift.check('facts_lbl_preagg')) AS problems_v24_after;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.check_parity() AS post_update_parity_diff;
COMMIT;

-- After refresh, v24 remains compact (pooled slots copied cleanly).
SELECT sum(preagg_bytes) <= 220000 AS compact_deps_v24_after
FROM sift.parts('facts_lbl_preagg');

DROP SCHEMA preagg_deps_size CASCADE;
DROP EXTENSION pg_sift;
