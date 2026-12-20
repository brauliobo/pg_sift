-- Verify exact/bounded filtered multi-period UNION ALL pushdown across all 12 API shapes
-- (metrics, doc, rpi) x (m=10, doc_k1, doc_k1+pol, tag=neg), on both
-- standalone sift_col and partial (WHERE deleted_at IS NULL) + sift_preagg layouts, with
-- zero facts table scans, dirty-tail DML parity, and strict div0 / 22P02 error parity.
-- requires: build col
\pset format unaligned
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET enable_memoize = off;
SET enable_nestloop = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=64';
\ir test/common/sql/agg/base.sql
\ir test/common/sql/agg/same.sql

CREATE TABLE fu_dims (id int PRIMARY KEY, name text NOT NULL, type text NOT NULL);
CREATE TABLE fu_groups (dim_id int NOT NULL, group_id int NOT NULL, deleted_at timestamp);
CREATE TABLE fu_kind_map (source_id int NOT NULL, src_key text NOT NULL, out_k1 text NOT NULL, out_k2 text);
CREATE TABLE fu_dim_map (id int PRIMARY KEY, dim_type text NOT NULL, k1 text NOT NULL, k2 text, out_k1 text, out_k2 text, subscription_ids int[]);
CREATE TABLE fu_facts (
  id int PRIMARY KEY,
  dim_id int NOT NULL,
  source_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamp,
  metrics jsonb,
  doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO fu_dims VALUES (1, 'Alpha', 't1'), (2, 'Beta', 't2'), (3, 'Gamma', 't1');
INSERT INTO fu_groups VALUES (1, 10, NULL), (2, 10, NULL), (3, 99, NULL);
INSERT INTO fu_kind_map VALUES (1, 'clean', 'rooms', 'clean'), (1, 'food', 'food_drink', NULL);
INSERT INTO fu_dim_map VALUES
  (1, 't1', 'dining', 'breakfast', 'food_drink', 'breakfast', NULL),
  (2, 't2', 'dining', 'breakfast', 'food_drink', 'breakfast', '{}'),
  (3, 't1', 'noise', 'street', 'rooms', 'quietness', '{7}'),
  (4, 't1', 'bad_null', 'none', NULL, NULL, NULL);

INSERT INTO fu_facts
SELECT
  i,
  1 + (i % 3),
  1 + (i % 2),
  CASE WHEN i % 2 = 0 THEN date '2025-07-01' + (i % 120) ELSE date '2024-07-01' + (i % 120) END,
  CASE WHEN i % 29 = 0 THEN timestamp '2025-08-01 00:00:00' ELSE NULL END,
  jsonb_build_object(
    'overall', CASE WHEN i % 5 = 0 THEN 10 ELSE 7 + (i % 4) END,
    'clean', 6 + (i % 5),
    'food', 5 + (i % 6)
  ),
  jsonb_build_object(
    'mapped', CASE WHEN i % 7 = 0 THEN true ELSE NULL END,
    'items', jsonb_build_array(
      jsonb_build_object(
        'k1', CASE WHEN i % 7 = 0 THEN 'food_drink' ELSE 'dining' END,
        'k2', 'breakfast',
        'tag', CASE WHEN i % 3 = 0 THEN 'q' WHEN i % 3 = 1 THEN 'p' ELSE 'r' END,
        'val', 5.0 + (i % 6)
      ),
      jsonb_build_object(
        'k1', 'noise',
        'k2', 'street',
        'tag', 'q',
        'val', 4.0 + (i % 5)
      )
    )
  )
FROM generate_series(1, 384) i;

UPDATE fu_facts SET doc = doc - 'mapped' WHERE id % 7 <> 0;
CREATE UNIQUE INDEX fu_groups_active_pairs ON fu_groups (group_id, dim_id) WHERE deleted_at IS NULL;
CREATE INDEX fu_dims_col ON fu_dims USING sift_col (id, name, type) WITH (track_changes = id);
CREATE INDEX fu_dim_map_col ON fu_dim_map USING sift_col (id, subscription_ids, dim_type, k1, k2, out_k1, out_k2) WITH (track_changes = id);
CREATE INDEX fu_facts_col ON fu_facts USING sift_col (id, dim_id, source_id, event_date, deleted_at, metrics, doc)
WITH (
  key_order = 'dim_id, event_date',
  paths = 'metrics.* float8, doc.mapped astext, doc.items[]{k1 text, k2 text, tag text, val float8}',
  list_lookup = 'doc.items: dim_id -> fu_dims(id, type) | fu_dim_map(dim_type, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(subscription_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
  scope = 'group_id: dim_id -> fu_groups(dim_id, group_id) using fu_groups_active_pairs max_multiplicity(3)'
);
VACUUM (FREEZE, ANALYZE) fu_dims, fu_groups, fu_kind_map, fu_dim_map, fu_facts;

CREATE FUNCTION zero_fact_scans(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ ' on fu_facts( |$)' THEN
      n := n + 1;
    END IF;
  END LOOP;
  RETURN n = 0;
END $$;

CREATE FUNCTION fu_sql(kind text, filt text, overlap bool DEFAULT false) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  p2_lo date := CASE WHEN overlap THEN date '2025-05-01' ELSE date '2024-07-01' END;
  mapped_lat text := $m$
    LEFT JOIN LATERAL (
      SELECT out_k1, out_k2 FROM fu_dim_map m
      WHERE coalesce(m.subscription_ids, '{}'::int[]) = '{}'::int[]
        AND m.out_k1 IS NOT NULL
        AND m.dim_type = %s
        AND m.k1 = op.src_k1
        AND m.k2 = op.src_k2
        AND NOT jsonb_exists(r.doc, 'mapped')
      LIMIT 1
    ) raw_map ON true
  $m$;
  items_join text;
  filt_expr text;
  rev_cte text;
BEGIN
  items_join := format($o$
    SELECT
      CASE WHEN jsonb_exists(r.doc, 'mapped') THEN op.src_k1 ELSE raw_map.out_k1 END AS k1,
      CASE WHEN jsonb_exists(r.doc, 'mapped') THEN op.src_k2 ELSE raw_map.out_k2 END AS k2,
      op.tag, op.val
    FROM LATERAL (
      SELECT k1 AS src_k1, k2 AS src_k2, tag, val
      FROM jsonb_to_recordset(r.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
      WHERE val IS NOT NULL
    ) op %s
  $o$, format(mapped_lat, 'p.type'));

  filt_expr := CASE filt
    WHEN 'm10' THEN $f$(CAST(r.metrics ->> 'overall' AS float8) = 10)$f$
    WHEN 'doc_k1' THEN format($f$EXISTS (SELECT 1 FROM LATERAL (%s) mo WHERE mo.k1 IN ('food_drink'))$f$, items_join)
    WHEN 'doc_k1_tag' THEN format($f$EXISTS (SELECT 1 FROM LATERAL (%s) mo WHERE mo.k1 IN ('food_drink') AND mo.tag IN ('q'))$f$, items_join)
    WHEN 'tag_q' THEN $f$EXISTS (SELECT 1 FROM jsonb_to_recordset(r.doc['items']) AS x(k1 text, k2 text, tag text, val float8) WHERE x.val IS NOT NULL AND x.tag IN ('q'))$f$
  END;

  rev_cte := format($r$
    WITH props AS MATERIALIZED (
      SELECT p.*, jsonb_build_object('id', p.id, 'name', p.name) AS perset
      FROM fu_dims p WHERE p.id IN (SELECT dim_id FROM fu_groups WHERE deleted_at IS NULL AND group_id = 10)
    ),
    periods AS (
      SELECT * FROM (VALUES ('current', '2025-07-01'::date, '2026-06-30'::date), ('current-1', %L::date, '2025-06-30'::date)) v(period, lo, hi)
    ),
    all_dates AS (SELECT period FROM periods),
    facts AS (
      SELECT r.id, r.dim_id, r.source_id, r.metrics, r.doc, 'current'::text AS bucket_period, p.type AS dim_type
      FROM fu_facts r INNER JOIN props p ON p.id = r.dim_id
      WHERE r.deleted_at IS NULL AND r.event_date >= '2025-07-01' AND r.event_date <= '2026-06-30' AND %s
      UNION ALL
      SELECT r.id, r.dim_id, r.source_id, r.metrics, r.doc, 'current-1'::text AS bucket_period, p.type AS dim_type
      FROM fu_facts r INNER JOIN props p ON p.id = r.dim_id
      WHERE r.deleted_at IS NULL AND r.event_date >= %L AND r.event_date <= '2025-06-30' AND %s
    )
  $r$, p2_lo, filt_expr, p2_lo, filt_expr);

  IF kind = 'metrics' THEN
    RETURN rev_cte || $q$,
      parsed_metrics AS (
        SELECT r.id, r.dim_id, r.bucket_period AS period,
          coalesce(rm.out_k1, split_part(k.key, '_', 1)) AS k1,
          coalesce(rm.out_k2, nullif(split_part(k.key, '_', 2), '')) AS k2,
          CAST(k.value #>> '{}' AS float8) AS metric_val
        FROM facts r
        CROSS JOIN LATERAL jsonb_each(r.metrics) AS k(key, value)
        LEFT JOIN fu_kind_map rm ON rm.source_id = r.source_id AND rm.src_key = k.key
      ),
      grouped AS (
        SELECT coalesce(a.k1, 'overall') AS k1, a.k2, d.period,
          a.val, coalesce(a.rc, 0) AS facts_count, a.nps
        FROM all_dates d
        LEFT JOIN (
          SELECT coalesce(k1, 'overall') AS k1, k2, period,
            round(avg(metric_val)::numeric, 6) AS val,
            coalesce(count(DISTINCT id), 0) AS rc,
            json_build_object('v', round((100 * ((count(DISTINCT id) FILTER (WHERE metric_val >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE metric_val < 6.0)::float8 / nullif(count(DISTINCT id), 0))))::numeric, 6)) AS nps
          FROM parsed_metrics GROUP BY k1, k2, period
        ) a ON d.period = a.period
      )
      SELECT k1, k2, period, val, facts_count, nps::text FROM grouped ORDER BY (k1 = 'overall') DESC, k1, k2 NULLS FIRST, period
    $q$;
  END IF;

  IF kind = 'doc' THEN
    RETURN rev_cte || format($q$,
      mapped_item_rows AS MATERIALIZED (
        SELECT r.id, r.dim_id, r.bucket_period, mo.k1, mo.k2, mo.tag, mo.val
        FROM facts r
        INNER JOIN LATERAL (%s) mo ON true
      ),
      mapped_doc AS (
        SELECT id, dim_id, bucket_period, k1, k2, avg(val) AS val,
          count(id) FILTER (WHERE tag = 'p') AS p_count, count(id) AS items_count
        FROM mapped_item_rows WHERE k1 IS NOT NULL GROUP BY id, dim_id, bucket_period, k1, k2
        UNION ALL
        SELECT id, dim_id, bucket_period, k1, NULL::text, avg(val),
          count(id) FILTER (WHERE tag = 'p'), count(id)
        FROM mapped_item_rows WHERE k1 IS NOT NULL GROUP BY id, dim_id, bucket_period, k1
        UNION ALL
        SELECT id, dim_id, bucket_period, NULL::text, NULL::text, avg(val),
          count(id) FILTER (WHERE tag = 'p'), count(id)
        FROM mapped_item_rows GROUP BY id, dim_id, bucket_period
      ),
      doc AS (
        SELECT coalesce(k1, 'overall') AS k1, k2, d.period,
          round(avg(val)::numeric, 6) AS val, CAST(sum(p_count) AS int) AS n_p,
          coalesce(count(DISTINCT id), 0) AS facts_count
        FROM all_dates d LEFT JOIN mapped_doc r ON d.period = r.bucket_period
        GROUP BY k1, k2, d.period
      )
      SELECT k1, k2, period, val, n_p, facts_count FROM doc ORDER BY (k1 = 'overall') DESC, k1, k2 NULLS FIRST, period
    $q$, replace(items_join, 'p.type', 'r.dim_type'));
  END IF;

  RETURN rev_cte || format($q$,
    mapped_item_rows AS MATERIALIZED (
      SELECT r.id, r.dim_id, r.bucket_period, mo.k1, mo.k2, mo.tag, mo.val
      FROM facts r
      INNER JOIN LATERAL (%s) mo ON true
    ),
    mapped_doc AS (
      SELECT id, dim_id, bucket_period, k1, k2, avg(val) AS val,
        count(id) FILTER (WHERE tag = 'p') AS p_count, count(id) AS items_count
      FROM mapped_item_rows WHERE k1 IS NOT NULL GROUP BY id, dim_id, bucket_period, k1, k2
      UNION ALL
      SELECT id, dim_id, bucket_period, k1, NULL::text, avg(val),
        count(id) FILTER (WHERE tag = 'p'), count(id)
      FROM mapped_item_rows WHERE k1 IS NOT NULL GROUP BY id, dim_id, bucket_period, k1
      UNION ALL
      SELECT id, dim_id, bucket_period, NULL::text, NULL::text, avg(val),
        count(id) FILTER (WHERE tag = 'p'), count(id)
      FROM mapped_item_rows GROUP BY id, dim_id, bucket_period
    ),
    doc AS (
      SELECT coalesce(k1, 'overall') AS k1, k2, d.period,
        avg(val) AS value, CAST(sum(p_count) AS int) AS p_count,
        coalesce(count(DISTINCT id), 0) AS facts_count, count(DISTINCT dim_id) AS dims_count,
        json_build_object('value', (100 * ((count(DISTINCT id) FILTER (WHERE val >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE val < 6.0)::float8 / nullif(count(DISTINCT id), 0))))) AS nps
      FROM all_dates d LEFT JOIN mapped_doc r ON d.period = r.bucket_period
      GROUP BY k1, k2, d.period
    ),
    parsed_metrics AS (
      SELECT r.id, r.dim_id, r.bucket_period AS period,
        coalesce(rm.out_k1, split_part(k.key, '_', 1)) AS k1,
        coalesce(rm.out_k2, nullif(split_part(k.key, '_', 2), '')) AS k2,
        CAST(k.value #>> '{}' AS float8) AS metric_val
      FROM facts r
      CROSS JOIN LATERAL jsonb_each(r.metrics) AS k(key, value)
      LEFT JOIN fu_kind_map rm ON rm.source_id = r.source_id AND rm.src_key = k.key
    ),
    metrics AS (
      SELECT coalesce(a.k1, 'overall') AS k1, a.k2, d.period,
        a.value, coalesce(a.facts_count, 0) AS facts_count, coalesce(a.dims_count, 0) AS dims_count,
        coalesce(a.nps, json_build_object('value', CAST(NULL AS float8))) AS nps
      FROM all_dates d LEFT JOIN (
        SELECT coalesce(k1, 'overall') AS k1, k2, period,
          avg(metric_val) AS value, coalesce(count(DISTINCT id), 0) AS facts_count, count(DISTINCT dim_id) AS dims_count,
          json_build_object('value', (100 * ((count(DISTINCT id) FILTER (WHERE metric_val >= 8.0)::float8 / nullif(count(DISTINCT id), 0)) - (count(DISTINCT id) FILTER (WHERE metric_val < 6.0)::float8 / nullif(count(DISTINCT id), 0))))) AS nps
        FROM parsed_metrics GROUP BY k1, k2, period
      ) a ON d.period = a.period
    ),
    grouped AS (
      SELECT coalesce(s.k1, r.k1) AS k1, coalesce(s.k2, r.k2) AS k2,
        coalesce(s.period, r.period) AS period,
        coalesce(((coalesce(s.value * s.facts_count, 0) + coalesce(r.value * r.facts_count, 0)) / nullif(coalesce(s.facts_count, 0) + coalesce(r.facts_count, 0), 0)), s.value, r.value) AS value,
        coalesce(r.facts_count, s.facts_count) AS facts_count,
        s.value AS doc_value, s.facts_count AS doc_facts_count,
        r.value AS metrics_value, r.facts_count AS metrics_facts_count,
        s AS doc_rec, r AS metrics_rec
      FROM doc s FULL JOIN metrics r ON s.k1 = r.k1 AND coalesce(s.k2, '') = coalesce(r.k2, '') AND (s.k2 IS NULL) = (r.k2 IS NULL) AND s.period = r.period
    ),
    rpi_trended AS (
      SELECT w.*, json_build_object('change', round((100 * ((w.value / nullif(w._lag_value, 0)) - 1))::numeric, 6)) AS doc_trend
      FROM (SELECT g.*, lag(g.value, 1) OVER (PARTITION BY g.k1, g.k2 ORDER BY g.period DESC) AS _lag_value FROM grouped g) w
      WHERE w.period = 'current'
    ),
    trended AS (
      SELECT rt.k1, rt.k2, round(rt.value::numeric, 6) AS val, rt.facts_count,
        CASE WHEN (rt.doc_rec).value IS NOT NULL THEN CAST(jsonb_build_object('k1', (rt.doc_rec).k1, 'nps', (rt.doc_rec).nps, 'trend', CAST(rt.doc_trend AS jsonb)) AS json) END AS doc
      FROM rpi_trended rt
    )
    SELECT k1, k2, val, facts_count, doc::text FROM trended ORDER BY (k1 = 'overall') DESC, k1, k2 NULLS FIRST
  $q$, replace(items_join, 'p.type', 'r.dim_type'));
END $$;

-- 1. Standalone sift_col: all 12 shapes (zero facts scans + parity + Sift pushdown)
SELECT kind, filt,
       zero_fact_scans(fu_sql(kind, filt)) AS zero_scans,
       pushed(fu_sql(kind, filt)) AS sift_pushed,
       same(fu_sql(kind, filt)) AS parity
FROM unnest(ARRAY['metrics', 'doc', 'rpi']) kind
CROSS JOIN unnest(ARRAY['m10', 'doc_k1', 'doc_k1_tag', 'tag_q']) filt
ORDER BY kind, filt;

-- 2. Partial index (WHERE deleted_at IS NULL) + decoupled layout: all 12 shapes
DROP INDEX fu_facts_col;
CREATE INDEX fu_facts_partial ON fu_facts USING sift_col (id, dim_id, source_id, event_date, metrics, doc)
WITH (
  key_order = 'dim_id, event_date',
  paths = 'metrics.* float8, doc.mapped astext, doc.items[]{k1 text, k2 text, tag text, val float8}',
  list_lookup = 'doc.items: dim_id -> fu_dims(id, type) | fu_dim_map(dim_type, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(subscription_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
  scope = 'group_id: dim_id -> fu_groups(dim_id, group_id) using fu_groups_active_pairs max_multiplicity(3)'
)
WHERE (deleted_at IS NULL);
VACUUM (FREEZE, ANALYZE) fu_facts;

SELECT kind, filt,
       zero_fact_scans(fu_sql(kind, filt)) AS zero_scans,
       pushed(fu_sql(kind, filt)) AS sift_pushed,
       same(fu_sql(kind, filt)) AS parity
FROM unnest(ARRAY['metrics', 'doc', 'rpi']) kind
CROSS JOIN unnest(ARRAY['m10', 'doc_k1', 'doc_k1_tag', 'tag_q']) filt
ORDER BY kind, filt;

-- 3. Dirty tail DML (duplicate items, key-presence bypass, missing/scoped mappings, deleted rows, NULLs, out-of-group dim) + overlapping periods
INSERT INTO fu_facts VALUES
  (1001, 1, 1, '2025-07-15', NULL, '{"overall": 10, "clean": 10}', '{"mapped": false, "items": [{"k1": "food_drink", "k2": "breakfast", "tag": "q", "val": 9.0}, {"k1": "food_drink", "k2": "breakfast", "tag": "q", "val": 9.0}]}'),
  (1002, 2, 2, '2025-05-15', NULL, '{"overall": 10}', '{"items": [{"k1": "dining", "k2": "breakfast", "tag": "q", "val": 8.0}]}'),
  (1003, 1, 1, '2024-08-15', NULL, NULL, NULL),
  (1004, 3, 1, '2025-07-20', NULL, '{"overall": 10}', '{"items": [{"k1": "food_drink", "k2": "breakfast", "tag": "q", "val": 10.0}]}'),
  (1005, 1, 1, '2025-08-01', NULL, '{"overall": 10}', '{"items": [{"k1": "noise", "k2": "street", "tag": "q", "val": 6.0}]}');
DELETE FROM fu_facts WHERE id IN (5, 10, 15, 20);
UPDATE fu_facts SET deleted_at = '2025-09-01' WHERE id IN (25, 30);

-- Pending tail / unsealed WAL rows fail closed to PG scans with strict parity, then after maintenance/vacuum resume 0-scan pushdown
SELECT kind, filt,
       same(fu_sql(kind, filt, true)) AS parity
FROM unnest(ARRAY['metrics', 'doc', 'rpi']) kind
CROSS JOIN unnest(ARRAY['m10', 'doc_k1', 'doc_k1_tag', 'tag_q']) filt
ORDER BY kind, filt;

SELECT sift.maintain('fu_facts_partial'::regclass) IS NOT NULL AS maintained;
VACUUM (FREEZE, ANALYZE) fu_facts;

SELECT kind, filt,
       zero_fact_scans(fu_sql(kind, filt, true)) AS zero_scans,
       pushed(fu_sql(kind, filt, true)) AS sift_pushed,
       same(fu_sql(kind, filt, true)) AS parity
FROM unnest(ARRAY['metrics', 'doc', 'rpi']) kind
CROSS JOIN unnest(ARRAY['m10', 'doc_k1', 'doc_k1_tag', 'tag_q']) filt
ORDER BY kind, filt;

-- 4. Guard tests: div0 in arm qual and div0 in top, plus uncovered malformed JSONB cast (22P02)
SELECT same(replace(fu_sql('metrics', 'm10'), 'r.deleted_at IS NULL', 'r.deleted_at IS NULL AND (1 / (r.id - r.id)) = 0')) AS div0_arm_parity,
       zero_fact_scans(replace(fu_sql('metrics', 'm10'), 'r.deleted_at IS NULL', 'r.deleted_at IS NULL AND (1 / (r.id - r.id)) = 0')) AS div0_arm_zero_scans,
       same(replace(fu_sql('rpi', 'm10'), 'SELECT k1, k2, val', 'SELECT (1 / (facts_count - facts_count)) AS x, k1, k2, val')) AS div0_top_parity,
       zero_fact_scans(replace(fu_sql('rpi', 'm10'), 'SELECT k1, k2, val', 'SELECT (1 / (facts_count - facts_count)) AS x, k1, k2, val')) AS div0_top_zero_scans;

INSERT INTO fu_facts VALUES (1006, 1, 1, '2025-07-16', NULL, '{"overall": 10, "unindexed_bad": "not_a_float"}', NULL);
SELECT same(replace(fu_sql('metrics', 'm10'), $$'overall'$$, $$'unindexed_bad'$$)) AS malformed_22p02_parity;

DROP FUNCTION fu_sql(text, text, bool), zero_fact_scans(text);
DROP FUNCTION IF EXISTS outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text), same(text);
DROP TABLE fu_facts, fu_dim_map, fu_kind_map, fu_groups, fu_dims;
