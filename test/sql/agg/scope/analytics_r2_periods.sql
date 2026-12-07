-- Track R2: periods VALUES <@ (F_ELEM_CONTAINED_BY_RANGE / @>), JOIN_SEMI scope pairs,
-- date_trunc('month', ...) with periods, rows_counted (count(DISTINCT pk)) when p->once,
-- and compound 2-hop tenant_id UNION semi-join matching (including IS NOT NULL index predicates),
-- plus count(DISTINCT entity_id) parity, boundary semantics ([), [], (], empty, NULL, unbounded),
-- tsrange/tstzrange, and live L0 overlay / pair-edit parity.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_clusters (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  entity_id bigint NOT NULL,
  cluster_id bigint NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_active_pairs
  ON entity_clusters (entity_id, cluster_id)
  WHERE deleted_at IS NULL;
CREATE INDEX entity_clusters_journal
  ON entity_clusters USING sift_col (entity_id, cluster_id)
  WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

CREATE TABLE assignments (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  entity_id bigint,
  cluster_id bigint,
  tenant_id bigint NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX assignments_active_entity_pairs
  ON assignments (entity_id, tenant_id)
  WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE UNIQUE INDEX assignments_active_cluster_pairs
  ON assignments (cluster_id, tenant_id)
  WHERE deleted_at IS NULL AND cluster_id IS NOT NULL;
CREATE INDEX assignments_entity_journal
  ON assignments USING sift_col (entity_id, tenant_id)
  WITH (track_changes = 'ctid') WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE INDEX assignments_cluster_journal
  ON assignments USING sift_col (cluster_id, tenant_id)
  WITH (track_changes = 'ctid') WHERE deleted_at IS NULL AND cluster_id IS NOT NULL;

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id bigint NOT NULL,
  src_id int NOT NULL,
  prod_id int NOT NULL,
  event_date date,
  deleted_at timestamptz,
  updated_at timestamptz NOT NULL,
  region_code text NOT NULL,
  comp boolean NOT NULL,
  kind text NOT NULL,
  doc jsonb,
  notes jsonb NOT NULL,
  items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- Cluster 1 -> entities 1, 2 (plus soft-deleted entity 4); Cluster 2 -> entity 3.
-- Tenant 101 -> cluster 1 (entities 1, 2) + direct entity 4 (and soft-deleted direct entity 3).
-- Tenant 102 -> cluster 2 (entity 3).
INSERT INTO entity_clusters (entity_id, cluster_id, deleted_at) VALUES
  (1, 1, NULL), (2, 1, NULL), (3, 2, NULL), (4, 1, TIMESTAMPTZ '2025-01-01 00:00:00Z');
INSERT INTO assignments (entity_id, cluster_id, tenant_id, deleted_at) VALUES
  (NULL, 1, 101, NULL),
  (4, NULL, 101, NULL),
  (3, NULL, 101, TIMESTAMPTZ '2025-01-01 00:00:00Z'),
  (NULL, 2, 102, NULL);

INSERT INTO facts
SELECT
  g,
  ((g - 1) / 1536) + 1,
  ((g - 1) % 4) + 1,
  ((g - 1) % 3) + 1,
  CASE
    WHEN g % 512 = 0 THEN NULL
    WHEN ((g - 1) / 1536) + 1 = 1 THEN DATE '2025-01-01' + ((g - 1) % 365)
    WHEN ((g - 1) / 1536) + 1 = 2 THEN DATE '2024-01-01' + ((g - 1) % 366)
    WHEN ((g - 1) / 1536) + 1 = 3 THEN DATE '2024-01-01' + ((g - 1) % 731)
    ELSE DATE '2025-06-01' + ((g - 1) % 214)
  END,
  CASE WHEN g % 256 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
  TIMESTAMPTZ '2025-01-01 00:00:00Z' + ((g % 365) || ' days')::interval,
  (ARRAY['US', 'GB', 'DE', 'BR'])[1 + (g % 4)],
  (g % 2 = 0),
  (ARRAY['a', 'b', 'c'])[1 + (g % 3)],
  CASE WHEN g % 333 = 0 THEN NULL ELSE
    format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
      round((4.0 + (g % 61) * 0.1)::numeric, 1),
      round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
      round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
  END,
  '[{"kind":"note"}]'::jsonb,
  format(
    '{"lang":"%s","mapped":"%s","entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
    (ARRAY['en', 'es', 'de'])[1 + (g % 3)],
    CASE WHEN g % 2 = 0 THEN 'yes' ELSE 'no' END,
    (ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
    (ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
    CASE WHEN (g % 10) >= 6 THEN 'pos' WHEN (g % 10) <= 2 THEN 'neg' ELSE 'neu' END,
    round((4.0 + (g % 61) * 0.1)::numeric, 1)
  )::jsonb
FROM generate_series(1, 6144) g;

-- Explicit boundary dates: 2025-12-31, 2024-12-31, and 2026-01-01
INSERT INTO facts VALUES
  (7001, 1, 1, 1, DATE '2025-12-31', NULL, TIMESTAMPTZ '2025-12-31 00:00:00Z', 'US', true, 'a', '{"overall":9.2}'::jsonb, '[]'::jsonb, '{}'::jsonb),
  (7002, 2, 1, 1, DATE '2024-12-31', NULL, TIMESTAMPTZ '2024-12-31 00:00:00Z', 'GB', false, 'b', '{"overall":5.4}'::jsonb, '[]'::jsonb, '{}'::jsonb),
  (7003, 4, 1, 1, DATE '2025-12-31', NULL, TIMESTAMPTZ '2025-12-31 00:00:00Z', 'DE', true, 'c', '{"overall":8.0}'::jsonb, '[]'::jsonb, '{}'::jsonb);

VACUUM (FREEZE, ANALYZE) facts, entity_clusters, assignments;

CREATE INDEX facts_cluster_col ON facts USING sift_col (
  id, entity_id, src_id, prod_id, event_date, deleted_at, updated_at,
  region_code, comp, kind, doc, notes, items
) WITH (
  key_order = 'entity_id, event_date',
  paths = 'doc.* float8, notes[]{kind text}, items.lang astext, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
  buckets = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
  track_changes = 'ctid',
  scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3);
           tenant_id: entity_id -> assignments(entity_id, tenant_id) using assignments_active_entity_pairs | assignments(cluster_id, tenant_id) using assignments_active_cluster_pairs via entity_clusters(cluster_id, entity_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

-- Timestamp / timestamptz secondary table to verify tsrange and tstzrange periods
CREATE TABLE ts_facts (
  id bigint PRIMARY KEY,
  entity_id bigint NOT NULL,
  event_ts timestamptz,
  deleted_at timestamptz,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO ts_facts
SELECT g, ((g - 1) % 3) + 1,
  CASE WHEN g % 250 = 0 THEN NULL ELSE TIMESTAMPTZ '2024-01-01 00:00:00Z' + ((g % 730) || ' days')::interval + ((g % 24) || ' hours')::interval END,
  CASE WHEN g % 180 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
  format('{"overall":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 3000) g;

VACUUM (FREEZE, ANALYZE) ts_facts;

CREATE INDEX ts_facts_col ON ts_facts USING sift_col (id, entity_id, event_ts, deleted_at, doc) WITH (
  key_order = 'entity_id, event_ts',
  paths = 'doc.* float8',
  buckets = 'doc.*: [6.0, 8.0]',
  track_changes = 'ctid',
  scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

CREATE FUNCTION pg_temp.check_case(
  label text,
  q text,
  want_summary boolean DEFAULT true
) RETURNS TABLE(test_name text, parity_ok boolean, got_summary boolean) LANGUAGE plpgsql AS $$
DECLARE
  pj jsonb;
  sift_rows jsonb;
  pg_rows jsonb;
  is_summary boolean;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO pj;
  is_summary := jsonb_path_exists(pj, '$.**."Scope Source" ? (@ == "Stored summary")')
    AND NOT jsonb_path_exists(pj, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")');
  EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;
  SET LOCAL sift.enable_agg = on;
  IF sift_rows IS DISTINCT FROM pg_rows THEN
    RAISE EXCEPTION '%: PG-vs-Sift parity mismatch! sift=% pg=%', label, sift_rows, pg_rows;
  END IF;
  IF want_summary AND NOT is_summary THEN
    RAISE EXCEPTION '%: expected Stored summary, got plan=%', label, pj;
  END IF;
  RETURN QUERY SELECT label, true, is_summary;
END $$;

CREATE TABLE r2_cases (ord int, label text, want_summary boolean, q text);
INSERT INTO r2_cases VALUES
  (1, 'T2_periods_month_summary', true, $$
    WITH periods(p, rng) AS (
      VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
             ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows,
           count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (2, 'T2_periods_month_dist_entity_parity', false, $$
    WITH periods(p, rng) AS (
      VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
             ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows,
           count(DISTINCT f.entity_id) AS n_ent,
           count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (3, 'T7_tenant_summary', true, $$
    SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows,
           count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
      AND f.entity_id IN (
        SELECT entity_id FROM assignments WHERE deleted_at IS NULL AND tenant_id = 101 AND entity_id IS NOT NULL
        UNION
        SELECT ec.entity_id FROM assignments a JOIN entity_clusters ec ON ec.cluster_id = a.cluster_id
        WHERE a.deleted_at IS NULL AND ec.deleted_at IS NULL AND a.tenant_id = 101
      )
  $$),
  (4, 'T7_tenant_dist_entity_parity', false, $$
    SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows,
           count(DISTINCT f.entity_id) AS n_ent,
           count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
      AND f.entity_id IN (
        SELECT entity_id FROM assignments WHERE deleted_at IS NULL AND tenant_id = 101 AND entity_id IS NOT NULL
        UNION
        SELECT ec.entity_id FROM assignments a JOIN entity_clusters ec ON ec.cluster_id = a.cluster_id
        WHERE a.deleted_at IS NULL AND ec.deleted_at IS NULL AND a.tenant_id = 101
      )
  $$),
  (5, 'T7_plus_T2_periods_month_summary', true, $$
    WITH periods(p, rng) AS (
      VALUES ('cur_closed', daterange('2025-01-01', '2025-12-31', '[]')),
             ('cur_half_open', daterange('2025-01-01', '2025-12-31', '[)')),
             ('empty_p', 'empty'::daterange),
             ('null_p', NULL::daterange)
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows,
           count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (
        SELECT entity_id FROM assignments WHERE deleted_at IS NULL AND tenant_id = 101 AND entity_id IS NOT NULL
        UNION
        SELECT ec.entity_id FROM assignments a JOIN entity_clusters ec ON ec.cluster_id = a.cluster_id
        WHERE a.deleted_at IS NULL AND ec.deleted_at IS NULL AND a.tenant_id = 101
      )
    GROUP BY 1, 2
  $$),
  (6, 'periods_commuted_contains_overlap', true, $$
    WITH periods(p, rng) AS (
      VALUES ('overlap_a', daterange('2024-06-01', '2025-06-30', '[]')),
             ('overlap_b', daterange('2025-01-01', '2025-12-31', '(]'))
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           count(*), count(DISTINCT f.id), round(sum((f.doc->>'overall')::float8)::numeric, 6)
    FROM facts f
    JOIN periods ON periods.rng @> f.event_date
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (7, 'periods_all_empty_and_null', true, $$
    WITH periods(p, rng) AS (
      VALUES ('empty_r', 'empty'::daterange),
             ('null_r', NULL::daterange)
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           count(*), count(DISTINCT f.id)
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (8, 'periods_unbounded_lo_with_nulls', true, $$
    WITH periods(p, rng) AS (
      VALUES ('u1', daterange(NULL, '2024-12-31', '[]')),
             ('u2', daterange(NULL, '2025-06-30', '[)'))
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           count(*), count(DISTINCT f.id)
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (9, 'periods_unbounded_hi_with_nulls', true, $$
    WITH periods(p, rng) AS (
      VALUES ('u1', daterange('2025-01-01', NULL, '[)')),
             ('u2', daterange('2025-06-01', NULL, '(]'))
    )
    SELECT periods.p, date_trunc('month', f.event_date) AS mo,
           count(*), count(DISTINCT f.id)
    FROM facts f
    JOIN periods ON f.event_date <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$),
  (10, 'periods_tstzrange_month', true, $$
    WITH periods(p, rng) AS (
      VALUES ('cur', tstzrange('2025-01-01 00:00:00Z', '2026-01-01 00:00:00Z', '[)')),
             ('prev', tstzrange('2024-01-01 00:00:00Z', '2025-01-01 00:00:00Z', '[)'))
    )
    SELECT periods.p, date_trunc('month', f.event_ts) AS mo,
           round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS n_rows
    FROM ts_facts f
    JOIN periods ON f.event_ts <@ periods.rng
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
    GROUP BY 1, 2
  $$);

SELECT test_name, parity_ok, got_summary
FROM r2_cases, LATERAL pg_temp.check_case(label, q, want_summary)
ORDER BY ord;

-- Live L0 overlay + pair edits: insert boundary/null facts, soft-delete, update event_date, edit assignments & entity_clusters
INSERT INTO facts VALUES
  (8001, 1, 1, 1, DATE '2025-12-31', NULL, TIMESTAMPTZ '2025-12-31 00:00:00Z', 'US', true, 'a', '{"overall":9.8}'::jsonb, '[]'::jsonb, '{}'::jsonb),
  (8002, 4, 1, 1, NULL, NULL, TIMESTAMPTZ '2025-12-31 00:00:00Z', 'US', true, 'a', '{"overall":4.2}'::jsonb, '[]'::jsonb, '{}'::jsonb),
  (8003, 3, 1, 1, DATE '2025-03-15', NULL, TIMESTAMPTZ '2025-03-15 00:00:00Z', 'DE', false, 'b', '{"overall":8.5}'::jsonb, '[]'::jsonb, '{}'::jsonb);
UPDATE facts SET deleted_at = TIMESTAMPTZ '2025-07-01 00:00:00Z' WHERE id = 7001;
UPDATE facts SET event_date = DATE '2025-05-15' WHERE id = 7002;
DELETE FROM facts WHERE id = 100;
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (5, 1);
INSERT INTO facts VALUES
  (8004, 5, 1, 1, DATE '2025-04-10', NULL, TIMESTAMPTZ '2025-04-10 00:00:00Z', 'BR', true, 'a', '{"overall":8.9}'::jsonb, '[]'::jsonb, '{}'::jsonb);
UPDATE assignments SET deleted_at = NULL WHERE entity_id = 3 AND tenant_id = 101;
INSERT INTO ts_facts VALUES
  (4001, 1, TIMESTAMPTZ '2025-07-01 12:00:00Z', NULL, '{"overall": 9.1}'::jsonb),
  (4002, 1, NULL, NULL, '{"overall": 4.0}'::jsonb);
DELETE FROM ts_facts WHERE id = 10;

SELECT test_name || '_live' AS test_name, parity_ok, got_summary
FROM r2_cases, LATERAL pg_temp.check_case(label, q, want_summary)
WHERE ord IN (1, 2, 3, 4, 5, 6, 8, 9, 10)
ORDER BY ord;

-- Representative EXPLAIN (COSTS OFF) for T2 and T7
EXPLAIN (COSTS OFF)
WITH periods(p, rng) AS (
  VALUES ('cur', daterange('2025-01-01', '2025-12-31', '[]')),
         ('prev', daterange('2024-01-01', '2024-12-31', '[]'))
)
SELECT periods.p, date_trunc('month', f.event_date) AS mo,
       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS n_rows,
       count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
FROM facts f
JOIN periods ON f.event_date <@ periods.rng
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1, 2;

EXPLAIN (COSTS OFF)
SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
       count(DISTINCT f.id) AS n_rows,
       count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
  AND f.entity_id IN (
    SELECT entity_id FROM assignments WHERE deleted_at IS NULL AND tenant_id = 101 AND entity_id IS NOT NULL
    UNION
    SELECT ec.entity_id FROM assignments a JOIN entity_clusters ec ON ec.cluster_id = a.cluster_id
    WHERE a.deleted_at IS NULL AND ec.deleted_at IS NULL AND a.tenant_id = 101
  );

DROP TABLE r2_cases, ts_facts, facts, assignments, entity_clusters;
