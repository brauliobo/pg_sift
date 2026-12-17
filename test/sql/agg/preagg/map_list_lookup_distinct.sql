-- 1-level Sift Aggregate (SELECT DISTINCT and GROUP BY) over list_lookup preagg:
-- (a) choose_preagg must require a list_lookup candidate to cover all needed dims,
--     so a narrower 1-dim cube (label) does not shadow a covering 2-dim cube (label, band).
-- (b) 1-level SiftAggMapPreagg must bind SiftDerivedListPart cubes directly,
--     answering from stored aggregates with zero raw granule scans and skipping
--     the deferred lookup table scan when all granules are covered, while
--     preserving exact parity for bypass-key rows and stale lookup invalidation.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA map_list_lookup_distinct;
SET search_path = map_list_lookup_distinct, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 64) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    inactive timestamp,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 8), i, NULL
FROM generate_series(1, 64) i;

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
SELECT i, NULL::int[], 'k' || (i % 4), 't' || ((i / 4) % 8), 'c' || ((i / 32) % 16),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 32) % 8)
FROM generate_series(0, 511) i;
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
    1 + (i % 64),
    (date '2025-01-01' + ((i * 5) % 360))::date,
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'tag', 't' || (i % 8),
                'code', 'c' || (i % 16),
                'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END,
                'val', CASE WHEN i % 17 = 0 THEN NULL ELSE (i % 10)::float8 END
            ),
            jsonb_build_object(
                'tag', 't' || ((i + 1) % 8),
                'code', 'c' || ((i + 2) % 16),
                'flag', 'x',
                'val', ((i + 3) % 10)::float8
            )
        )
    ) || CASE WHEN i % 512 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
    preagg = 'off'
);

-- Narrower 1-dim list_lookup preagg (label only) created first so OID/cost favors it if dims are not checked.
CREATE INDEX facts_items_lbl_preagg ON facts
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

-- Wider 2-dim list_lookup preagg (label, band) covering both grouping keys.
CREATE INDEX facts_items_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'label, band',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

VACUUM (ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    diff_ab bigint;
    diff_ba bigint;
    n_sift  bigint;
BEGIN
    CREATE TEMP TABLE IF NOT EXISTS _res_sift (r text) ON COMMIT PRESERVE ROWS;
    CREATE TEMP TABLE IF NOT EXISTS _res_pg   (r text) ON COMMIT PRESERVE ROWS;
    TRUNCATE _res_sift, _res_pg;
    EXECUTE 'INSERT INTO _res_sift SELECT row_to_json(t)::text FROM (' || q || ') t';
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO _res_pg SELECT row_to_json(t)::text FROM (' || q || ') t';
    SELECT count(*) INTO n_sift FROM _res_sift;
    SELECT count(*) INTO diff_ab FROM (SELECT * FROM _res_sift EXCEPT ALL SELECT * FROM _res_pg) x;
    SELECT count(*) INTO diff_ba FROM (SELECT * FROM _res_pg EXCEPT ALL SELECT * FROM _res_sift) x;
    RETURN n_sift > 0 AND diff_ab = 0 AND diff_ba = 0;
END$$;

CREATE FUNCTION pg_temp.check_stored_plan(q text)
RETURNS TABLE(sift_nodes int, stored_ok boolean, raw_zero boolean, no_fallback boolean)
LANGUAGE plpgsql AS $$
DECLARE
    pg18 boolean := current_setting('server_version_num')::int >= 180000;
    j jsonb;
    n_sift int;
    n_stored int;
    n_raw int;
    fb text;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE' || CASE WHEN pg18 THEN ', SIFT' ELSE '' END || ', FORMAT JSON) ' || q INTO j;
    WITH RECURSIVE nodes(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*)::int,
        COALESCE(SUM((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int), 0),
        COALESCE(SUM((n->'Sift'->'Granules'->>'Scanned')::int), 0),
        string_agg(COALESCE(n->'Sift'->>'Fallback Reason', ''), ',')
    INTO n_sift, n_stored, n_raw, fb
    FROM nodes
    WHERE n->>'Custom Plan Provider' = 'Sift Aggregate';

    sift_nodes := n_sift;
    stored_ok := (NOT pg18) OR n_stored > 0;
    raw_zero := (NOT pg18) OR n_raw = 0;
    no_fallback := (NOT pg18) OR position('no_matching_cube' in COALESCE(fb, '')) = 0;
    RETURN NEXT;
END$$;

-- Case 1: SELECT DISTINCT (label, band) wrapped in outer json_agg (1-level Sift Aggregate).
SELECT pg_temp.check_parity($q$
SELECT pairs.label,
       coalesce(json_agg(pairs.band ORDER BY pairs.band) FILTER (WHERE pairs.band IS NOT NULL), '[]'::json)::text AS bands
FROM (
  SELECT DISTINCT
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band
  FROM facts f
  INNER JOIN dim_entity e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT tag, code, val
    FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8)
    WHERE val IS NOT NULL
  ) i ON true
  LEFT JOIN LATERAL (
    SELECT m.label, m.band
    FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
      AND m.label IS NOT NULL
      AND m.kind = e.kind
      AND m.tag = i.tag
      AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE f.inactive IS NULL
    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
    AND e.id IN (SELECT entity_id FROM dim_group_members WHERE inactive IS NULL AND gid = 1)
    AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END) IS NOT NULL
) pairs
GROUP BY pairs.label
ORDER BY pairs.label
$q$) AS distinct_json_agg_parity;

SELECT * FROM pg_temp.check_stored_plan($q$
SELECT pairs.label,
       coalesce(json_agg(pairs.band ORDER BY pairs.band) FILTER (WHERE pairs.band IS NOT NULL), '[]'::json)::text AS bands
FROM (
  SELECT DISTINCT
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band
  FROM facts f
  INNER JOIN dim_entity e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT tag, code, val
    FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8)
    WHERE val IS NOT NULL
  ) i ON true
  LEFT JOIN LATERAL (
    SELECT m.label, m.band
    FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
      AND m.label IS NOT NULL
      AND m.kind = e.kind
      AND m.tag = i.tag
      AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE f.inactive IS NULL
    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
    AND e.id IN (SELECT entity_id FROM dim_group_members WHERE inactive IS NULL AND gid = 1)
    AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END) IS NOT NULL
) pairs
GROUP BY pairs.label
ORDER BY pairs.label
$q$);

-- Case 2: 1-level GROUP BY (label, band) with COUNT(*) and AVG(val).
SELECT pg_temp.check_parity($q$
SELECT
       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
       count(*) AS cnt,
       round(avg(i.val)::numeric, 4) AS avg_val
FROM facts f
INNER JOIN dim_entity e ON e.id = f.entity_id
INNER JOIN LATERAL (
  SELECT tag, code, val
  FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8)
  WHERE val IS NOT NULL
) i ON true
LEFT JOIN LATERAL (
  SELECT m.label, m.band
  FROM dim_rules m
  WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
    AND m.label IS NOT NULL
    AND m.kind = e.kind
    AND m.tag = i.tag
    AND m.code = i.code
    AND NOT jsonb_exists(f.doc, 'fixed')
  LIMIT 1
) r ON true
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND e.id IN (SELECT entity_id FROM dim_group_members WHERE inactive IS NULL AND gid = 1)
  AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END) IS NOT NULL
GROUP BY 1, 2
ORDER BY 1, 2
$q$) AS group_by_parity;

SELECT * FROM pg_temp.check_stored_plan($q$
SELECT
       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
       count(*) AS cnt,
       round(avg(i.val)::numeric, 4) AS avg_val
FROM facts f
INNER JOIN dim_entity e ON e.id = f.entity_id
INNER JOIN LATERAL (
  SELECT tag, code, val
  FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8)
  WHERE val IS NOT NULL
) i ON true
LEFT JOIN LATERAL (
  SELECT m.label, m.band
  FROM dim_rules m
  WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
    AND m.label IS NOT NULL
    AND m.kind = e.kind
    AND m.tag = i.tag
    AND m.code = i.code
    AND NOT jsonb_exists(f.doc, 'fixed')
  LIMIT 1
) r ON true
WHERE f.inactive IS NULL
  AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
  AND e.id IN (SELECT entity_id FROM dim_group_members WHERE inactive IS NULL AND gid = 1)
  AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END) IS NOT NULL
GROUP BY 1, 2
ORDER BY 1, 2
$q$);

-- Case 3: Stale lookup invalidation (modify dim_rules without rebuilding preagg).
UPDATE dim_rules SET band = 'bnd_updated' WHERE kind = 'k1' AND tag = 't1' AND code = 'c1';

SELECT pg_temp.check_parity($q$
SELECT pairs.label,
       coalesce(json_agg(pairs.band ORDER BY pairs.band) FILTER (WHERE pairs.band IS NOT NULL), '[]'::json)::text AS bands
FROM (
  SELECT DISTINCT
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band
  FROM facts f
  INNER JOIN dim_entity e ON e.id = f.entity_id
  INNER JOIN LATERAL (
    SELECT tag, code, val
    FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8)
    WHERE val IS NOT NULL
  ) i ON true
  LEFT JOIN LATERAL (
    SELECT m.label, m.band
    FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
      AND m.label IS NOT NULL
      AND m.kind = e.kind
      AND m.tag = i.tag
      AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE f.inactive IS NULL
    AND f.event_date BETWEEN date '2025-01-01' AND date '2025-12-31'
    AND e.id IN (SELECT entity_id FROM dim_group_members WHERE inactive IS NULL AND gid = 1)
    AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END) IS NOT NULL
) pairs
GROUP BY pairs.label
ORDER BY pairs.label
$q$) AS stale_lookup_parity;

DROP SCHEMA map_list_lookup_distinct CASCADE;
