-- Scope routing through dimension and materialized-key joins, and two-level
-- route EXPLAIN counters (kept/total and router skips).
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE UNLOGGED TABLE srm_units(unit_id int PRIMARY KEY, region text NOT NULL);
INSERT INTO srm_units SELECT i, 'r' || (i % 4) FROM generate_series(1, 44) i;

CREATE UNLOGGED TABLE srm_groups(group_id int, unit_id int, PRIMARY KEY(group_id, unit_id));
INSERT INTO srm_groups
  SELECT 1, i FROM generate_series(1, 44) i WHERE (i - 1) % 11 < 5
  UNION ALL
  SELECT 2, i FROM generate_series(1, 44) i WHERE (i - 1) % 11 BETWEEN 4 AND 6;

CREATE UNLOGGED TABLE srm_labels(src int, k text, label text, PRIMARY KEY(src, k));
INSERT INTO srm_labels SELECT i, k, k FROM generate_series(0, 7) i CROSS JOIN unnest(ARRAY['a', 'b', 'c']) k;

CREATE UNLOGGED TABLE srm_events(
  id int PRIMARY KEY,
  unit_id int NOT NULL,
  event_date date NOT NULL,
  src int,
  metrics jsonb,
  items jsonb
);
INSERT INTO srm_events
SELECT i,
       1 + (i / 1024) % 4 * 11 + i / 4096,
       date '2024-01-01' + CASE WHEN i % 1024 < 44 THEN i % 30 + i % 1024 / 22 * 366
                                ELSE 70 + (i * 31 % 260) + 366 * (1 + i % 6) END,
       i % 8,
       jsonb_build_object('a', i % 9, 'b', i % 5, 'c', i % 7),
       '[{"k":"a","v":2},{"k":"b","v":3}]'::jsonb
FROM generate_series(0, 44 * 1024 - 1) i;

CREATE INDEX srm_by_key ON srm_events(unit_id, event_date);
ALTER TABLE srm_events ALTER COLUMN event_date SET STATISTICS 500;
VACUUM (FREEZE, ANALYZE) srm_events, srm_units, srm_groups, srm_labels;

CREATE INDEX srm_groups_log ON srm_groups USING sift_col(unit_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX srm_events_col ON srm_events USING sift_col(id, unit_id, event_date, src, metrics, items)
  WITH (key_order = 'id', paths = 'metrics.* float8, items[]{k text, v float8}', preagg = 'off');
CREATE INDEX srm_by_group ON srm_events USING sift_scope(unit_id, event_date)
  WITH (base = 'srm_events_col', pairs = 'srm_groups(unit_id, group_id) using srm_groups_pkey', dims = 'src',
        measures = 'metrics.*: [6.0, 8.0]');

CREATE FUNCTION srm_check(tag text, q text, exp_kept int, exp_total int, exp_skips int, two_level boolean, exp_n int, exp_min_n int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  node jsonb;
  g jsonb;
  missing int;
  extra int;
  got_rows int;
  lo int;
  hi int;
  provider text;
  route text;
  kept int;
  total int;
  pruned int;
  zones int;
  raw int;
  stored int;
BEGIN
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE srm_want AS ' || q;

  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'CREATE TEMP TABLE srm_got AS ' || q;

  SELECT count(*) INTO missing FROM (TABLE srm_want EXCEPT ALL TABLE srm_got) d;
  SELECT count(*) INTO extra FROM (TABLE srm_got EXCEPT ALL TABLE srm_want) d;
  SELECT count(*), min(n), max(n) INTO got_rows, lo, hi FROM srm_got;
  DROP TABLE srm_want, srm_got;

  node := plan #> '{0,Plan}';
  g := node #> '{Sift,Granules}';
  provider := coalesce(node ->> 'Custom Plan Provider', node ->> 'Node Type');
  route := node ->> 'Scope Route';
  kept := (node ->> 'Scope Granules Kept')::int;
  total := (node ->> 'Scope Granules Total')::int;
  pruned := coalesce((g ->> 'Pruned By Scope Router')::int, 0);
  zones := coalesce((g ->> 'Pruned By Zone Map')::int, 0);
  raw := coalesce((g ->> 'Scanned')::int, 0);
  stored := coalesce((g ->> 'Answered From Stored Aggregates')::int, 0);

  IF missing <> 0 OR extra <> 0 THEN
    RETURN format('%s: PARITY missing=%s extra=%s', tag, missing, extra);
  END IF;
  IF got_rows <> exp_n THEN
    RETURN format('%s: ROWS got=%s exp=%s', tag, got_rows, exp_n);
  END IF;
  IF exp_min_n IS NOT NULL AND (lo <> exp_min_n OR hi <> exp_min_n) THEN
    RETURN format('%s: COUNT lo=%s hi=%s exp=%s', tag, lo, hi, exp_min_n);
  END IF;
  IF two_level AND provider <> 'Sift Two-Level Aggregate' THEN
    RETURN format('%s: PROVIDER got=%s', tag, provider);
  END IF;
  IF exp_kept IS NOT NULL THEN
    IF NOT two_level AND provider = 'Sift Scope Summary' THEN
      IF coalesce(node ->> 'Scope Index', '') NOT LIKE 'srm_by_group %'
         OR coalesce((node ->> 'Stored Summaries Read')::int, 0) <> 1
         OR NOT EXISTS (
           SELECT 1 FROM jsonb_array_elements(coalesce(node -> 'Plans', '[]'::jsonb)) p
           WHERE coalesce(p ->> 'Scope Route', '') LIKE 'srm_by_group %'
         ) THEN
        RETURN format('%s: BAD_SUMMARY idx=%s sum=%s', tag,
                      coalesce(node ->> 'Scope Index', '<null>'),
                      coalesce(node ->> 'Stored Summaries Read', '<null>'));
      END IF;
      RETURN 'ok summary=1';
    END IF;
    IF route IS NULL OR route NOT LIKE 'srm_by_group %' THEN
      RETURN format('%s: NO_ROUTE route=%s raw=%s stored=%s', tag, coalesce(route, '<null>'), raw, stored);
    END IF;
    IF kept <> exp_kept OR total <> exp_total OR pruned <> exp_skips THEN
      RETURN format('%s: COUNTS kept=%s/%s skips=%s exp=%s/%s skips=%s', tag, kept, total, pruned, exp_kept, exp_total, exp_skips);
    END IF;
    IF zones <> 0 OR raw + stored <> kept THEN
      RETURN format('%s: SCAN raw=%s stored=%s zones=%s kept=%s', tag, raw, stored, zones, kept);
    END IF;
    IF two_level AND stored <> 0 THEN
      RETURN format('%s: TWO_STORED stored=%s', tag, stored);
    END IF;
  END IF;
  RETURN format('ok kept=%s/%s skips=%s', coalesce(kept::text, '-'), coalesce(total::text, '-'), pruned);
END $$;

-- 1. Flat star (NOT MATERIALIZED)
SELECT srm_check('flat_star', $q$
  WITH chosen AS NOT MATERIALIZED (
    SELECT * FROM srm_units WHERE unit_id IN (SELECT unit_id FROM srm_groups WHERE group_id = 1)
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot, region FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot, region FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  )
  SELECT slot, label, region, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2, 3
$q$, 8, 17, 9, false, 24, 110) AS flat_star;

-- 2. Materialized star
SELECT srm_check('star', $q$
  WITH chosen AS MATERIALIZED (
    SELECT * FROM srm_units WHERE unit_id IN (SELECT unit_id FROM srm_groups WHERE group_id = 1)
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot, region FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot, region FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  )
  SELECT slot, label, region, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2, 3
$q$, 8, 17, 9, false, 24, 110) AS star;

-- 3. Materialized membership key list
SELECT srm_check('key_list', $q$
  WITH chosen AS MATERIALIZED (
    SELECT unit_id FROM srm_groups WHERE group_id = 2
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  )
  SELECT slot, label, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2
$q$, 5, 17, 12, false, 6, 264) AS key_list;

-- 4. Materialized dimension + membership join (wide window)
SELECT srm_check('wide_arm', $q$
  WITH chosen AS MATERIALIZED (
    SELECT unit_id FROM srm_units JOIN srm_groups USING (unit_id) WHERE group_id = 2
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-05-15'
  )
  SELECT slot, label, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2
$q$, 5, 17, 12, false, 6, NULL) AS wide_arm;

-- 5. Materialized independent key list (wide window)
SELECT srm_check('ids_wide', $q$
  WITH chosen AS MATERIALIZED (
    SELECT unit_id FROM srm_units WHERE unit_id IN (5,6,7,16,17,18,27,28,29,38,39,40)
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-05-15'
  )
  SELECT slot, label, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2
$q$, 5, 17, 12, false, 6, NULL) AS ids_wide;

-- 6. Direct two-level aggregate
SELECT srm_check('two', $q$
  WITH chosen AS NOT MATERIALIZED (
    SELECT unit_id FROM srm_groups WHERE group_id = 1
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  ), cells AS (
    SELECT slot, id, unit_id, k, avg(v) v FROM active
    CROSS JOIN LATERAL jsonb_to_recordset(items) i(k text, v float8)
    GROUP BY 1, 2, 3, 4
  )
  SELECT slot, k, avg(v), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM cells GROUP BY 1, 2
$q$, 8, 17, 9, true, 4, 440) AS two;

-- 7. Materialized two-level aggregate
SELECT srm_check('two_keys', $q$
  WITH chosen AS MATERIALIZED (
    SELECT * FROM srm_units WHERE unit_id IN (SELECT unit_id FROM srm_groups WHERE group_id = 1)
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  ), cells AS (
    SELECT slot, id, unit_id, k, avg(v) v FROM active
    CROSS JOIN LATERAL jsonb_to_recordset(items) i(k text, v float8)
    GROUP BY 1, 2, 3, 4
  )
  SELECT slot, k, avg(v), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM cells GROUP BY 1, 2
$q$, 8, 17, 9, true, 4, 440) AS two_keys;

-- 8. Materialized two-level aggregate with member subset (removing unit_id = 1 -> 418 facts/window)
SELECT srm_check('two_subset', $q$
  WITH chosen AS MATERIALIZED (
    SELECT * FROM srm_units WHERE unit_id IN (SELECT unit_id FROM srm_groups WHERE group_id = 1) AND unit_id <> 1
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-01-31'
  ), cells AS (
    SELECT slot, id, unit_id, k, avg(v) v FROM active
    CROSS JOIN LATERAL jsonb_to_recordset(items) i(k text, v float8)
    GROUP BY 1, 2, 3, 4
  )
  SELECT slot, k, avg(v), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM cells GROUP BY 1, 2
$q$, 8, 17, 9, true, 4, 418) AS two_subset;

-- 9. Independent key list containing an unmapped member (unit_id = 8 is in no group): must keep conservative parity
SELECT srm_check('ids_unmapped', $q$
  WITH chosen AS MATERIALIZED (
    SELECT unit_id FROM srm_units WHERE unit_id IN (5, 6, 8)
  ), active AS NOT MATERIALIZED (
    SELECT id, unit_id, src, metrics, items, 1 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2024-01-01' AND '2024-01-31'
    UNION ALL
    SELECT id, unit_id, src, metrics, items, 2 slot FROM srm_events JOIN chosen USING (unit_id)
    WHERE event_date BETWEEN '2025-01-01' AND '2025-05-15'
  )
  SELECT slot, label, avg((v #>> '{}')::float8), count(DISTINCT id) n, count(DISTINCT unit_id) ne
  FROM active CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN srm_labels d ON d.k = m.k AND d.src = active.src
  GROUP BY 1, 2
$q$, NULL, NULL, NULL, false, 6, NULL) AS ids_unmapped;

DROP FUNCTION srm_check(text, text, int, int, int, boolean, int, int);
DROP TABLE srm_events, srm_labels, srm_groups, srm_units;
DROP EXTENSION pg_sift;
