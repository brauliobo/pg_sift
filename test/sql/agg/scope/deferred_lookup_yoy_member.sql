-- Deferred scope lookups: COALESCE(lookup, map_key) fallback, multi-period VALUES
-- year-over-year joins, member-attribute rollups, and exact DISTINCT / principled refusal.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dly_units (
  unit int PRIMARY KEY,
  zone text NOT NULL,
  tier text NOT NULL
);
INSERT INTO dly_units
SELECT i,
       (ARRAY['north','south','east','west'])[1 + (i % 4)],
       (ARRAY['alpha','beta'])[1 + (i % 2)]
FROM generate_series(1, 8) i;

CREATE TABLE dly_links (
  band int NOT NULL,
  unit int NOT NULL,
  PRIMARY KEY (band, unit)
);
INSERT INTO dly_links
SELECT 10, i FROM generate_series(1, 4) i
UNION ALL
SELECT 20, i FROM generate_series(5, 8) i;

CREATE TABLE dly_vocab (
  origin int NOT NULL,
  code text NOT NULL,
  label text,
  PRIMARY KEY (origin, code)
);
INSERT INTO dly_vocab VALUES
  (1, 'main', 'main'),
  (1, 'rate_fast', 'rate'),
  (1, 'score_core', 'score'),
  (2, 'main', 'main'),
  (2, 'rate_fast', 'rate'),
  (2, 'score_core', NULL);

-- Colliding lookup: maps two distinct map keys to the same label.
CREATE TABLE dly_vocab_collide (
  origin int NOT NULL,
  code text NOT NULL,
  label text NOT NULL,
  PRIMARY KEY (origin, code)
);
INSERT INTO dly_vocab_collide VALUES
  (1, 'main', 'all'),
  (1, 'rate_fast', 'perf'),
  (1, 'score_core', 'perf'),
  (2, 'main', 'all'),
  (2, 'rate_fast', 'perf'),
  (2, 'score_core', 'perf');

CREATE TABLE dly_events (
  seq int PRIMARY KEY,
  unit int NOT NULL,
  stamp date NOT NULL,
  origin int NOT NULL,
  metrics jsonb NOT NULL
);
INSERT INTO dly_events
SELECT i,
       1 + ((i - 1) % 8),
       DATE '2024-01-01' + (((i - 1) / 24) % 730),
       1 + ((i - 1) % 2),
       jsonb_build_object(
         'main', ((i % 5) * 2),
         'rate_fast', (((i + 1) % 5) * 2),
         'score_core', (((i + 2) % 5) * 2)
       )
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) dly_units, dly_links, dly_vocab, dly_vocab_collide, dly_events;

CREATE INDEX dly_links_log ON dly_links
  USING sift_col (unit, band) WITH (track_changes = 'ctid');

CREATE INDEX dly_events_col ON dly_events
  USING sift_col (seq, unit, stamp, origin, metrics)
  WITH (key_order = 'unit,stamp', paths = 'metrics.* float8', buckets = 'metrics.*: [4.0, 8.0]', preagg = 'off');

CREATE INDEX dly_events_scope ON dly_events
  USING sift_scope (unit, stamp)
  WITH (base = 'dly_events_col', pairs = 'dly_links(unit, band) using dly_links_pkey',
        dims = 'origin', measures = 'metrics.*: [4.0, 8.0]');

CREATE FUNCTION dly_check(q text, expect_stored boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  p jsonb;
  d int;
  stored int;
  raw int;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE dly_want AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE dly_got AS ' || q INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE dly_want EXCEPT ALL TABLE dly_got)
    UNION ALL
    (TABLE dly_got EXCEPT ALL TABLE dly_want)
  ) delta;
  DROP TABLE dly_want, dly_got;

  p := j #> '{0,Plan}';
  stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
  raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;
  IF expect_stored AND (stored = 0 OR raw > 0) THEN
    RETURN format('NO_STORED stored=%s raw=%s', stored, raw);
  END IF;
  IF NOT expect_stored AND stored > 0 THEN
    RETURN format('UNEXPECTED_STORED stored=%s', stored);
  END IF;
  RETURN 'ok';
END $$;

-- 1. Control: direct map_each over 1 period
SELECT dly_check($q$
  SELECT m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM dly_events e
  CROSS JOIN LATERAL jsonb_each_text(e.metrics) m(k, v)
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
    AND e.stamp >= DATE '2025-01-01' AND e.stamp < DATE '2025-07-01'
  GROUP BY 1
$q$, true) AS control_map_1p;

-- 2. COALESCE(lookup.label, split_part(m.k, '_', 1)) across {lookup, map}
SELECT dly_check($q$
  SELECT COALESCE(v.label, split_part(m.k, '_', 1)) AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n
  FROM dly_events e
  CROSS JOIN LATERAL jsonb_each_text(e.metrics) m(k, v)
  LEFT JOIN dly_vocab v ON v.origin = e.origin AND v.code = m.k
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
    AND e.stamp >= DATE '2025-01-01' AND e.stamp < DATE '2025-07-01'
  GROUP BY 1
$q$, true) AS lookup_coalesce_1p;

-- 3. Multi-period VALUES YoY + COALESCE lookup + exact count(DISTINCT unit)
SELECT dly_check($q$
  SELECT p.slot,
         COALESCE(v.label, split_part(m.k, '_', 1)) AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(*) AS n,
         count(DISTINCT e.unit) AS n_units
  FROM dly_events e
  JOIN (VALUES (1, DATE '2025-01-01', DATE '2025-06-30'),
               (2, DATE '2024-01-01', DATE '2024-06-30')) p(slot, s, e)
    ON e.stamp >= p.s AND e.stamp <= p.e
  CROSS JOIN LATERAL jsonb_each_text(e.metrics) m(k, v)
  LEFT JOIN dly_vocab v ON v.origin = e.origin AND v.code = m.k
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
  GROUP BY 1, 2
$q$, true) AS lookup_yoy_distinct;

-- 4. Member-attribute rollup (dly_units.zone) + YoY + map_each + exact DISTINCT seq & unit
SELECT dly_check($q$
  SELECT p.slot,
         u.zone,
         m.k AS label,
         round(avg(m.v::float8)::numeric, 6) AS mean_val,
         count(DISTINCT e.seq) AS n_events,
         count(DISTINCT e.unit) AS n_units
  FROM dly_events e
  JOIN (VALUES (1, DATE '2025-01-01', DATE '2025-06-30'),
               (2, DATE '2024-01-01', DATE '2024-06-30')) p(slot, s, e)
    ON e.stamp >= p.s AND e.stamp <= p.e
  JOIN dly_units u ON u.unit = e.unit
  CROSS JOIN LATERAL jsonb_each_text(e.metrics) m(k, v)
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
  GROUP BY 1, 2, 3
$q$, true) AS member_attr_zone_yoy;

-- 5. Member-attribute rollup without map_each (with by_month + DISTINCT seq & unit)
SELECT dly_check($q$
  SELECT date_trunc('month', e.stamp)::date AS mo,
         u.tier,
         count(*) AS n,
         count(DISTINCT e.seq) AS n_events,
         count(DISTINCT e.unit) AS n_units
  FROM dly_events e
  JOIN dly_units u ON u.unit = e.unit
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
    AND e.stamp >= DATE '2025-01-01' AND e.stamp < DATE '2025-04-01'
  GROUP BY 1, 2
$q$, true) AS member_attr_month_distinct;

-- 6. Colliding-key count(DISTINCT seq) over map_each + lookup: principled refusal, exact parity
SELECT dly_check($q$
  SELECT COALESCE(v.label, m.k) AS label,
         count(DISTINCT e.seq) AS n_events
  FROM dly_events e
  CROSS JOIN LATERAL jsonb_each_text(e.metrics) m(k, v)
  LEFT JOIN dly_vocab_collide v ON v.origin = e.origin AND v.code = m.k
  WHERE e.unit IN (SELECT unit FROM dly_links WHERE band = 10)
    AND e.stamp >= DATE '2025-01-01' AND e.stamp < DATE '2025-07-01'
  GROUP BY 1
$q$, false) AS colliding_distinct_seq_refused;

DROP FUNCTION dly_check(text, boolean);
DROP TABLE dly_events, dly_vocab_collide, dly_vocab, dly_links, dly_units;
DROP EXTENSION pg_sift;
