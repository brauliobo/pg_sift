-- Deferred scope lookups across multi-period VALUES joins:
-- lookup children are prepared once per scope_run (Actual Loops = 1 across 1 and 3 periods),
-- lookup memory is freed before returning rows, and outer rescans still produce exact results.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dlr_links (
  unit int NOT NULL,
  band int NOT NULL,
  PRIMARY KEY (band, unit)
);
INSERT INTO dlr_links
  SELECT i, 1 FROM generate_series(1, 32) i
  UNION ALL
  SELECT i, 2 FROM generate_series(33, 64) i;

CREATE TABLE dlr_lkp (
  origin int NOT NULL,
  zone int NOT NULL,
  label text NOT NULL,
  PRIMARY KEY (origin, zone)
);
INSERT INTO dlr_lkp
  SELECT i / 2000, i % 2000, 'L' || (i % 10)
  FROM generate_series(0, 3999) i;

CREATE TABLE dlr_facts (
  id int PRIMARY KEY,
  unit int NOT NULL,
  stamp date NOT NULL,
  origin int NOT NULL,
  zone int NOT NULL,
  metrics jsonb NOT NULL
);
INSERT INTO dlr_facts
  SELECT i, 1 + (i % 64), DATE '2024-01-01' + ((i / 64) % 180),
         (i / 64) % 2, (i / 64) % 10,
         jsonb_build_object('amp', i % 11)
  FROM generate_series(0, 16383) i;

VACUUM (FREEZE, ANALYZE) dlr_links, dlr_lkp, dlr_facts;

CREATE INDEX dlr_links_log ON dlr_links USING sift_col (unit, band) WITH (track_changes = 'ctid');
CREATE INDEX dlr_facts_col ON dlr_facts USING sift_col (id, unit, stamp, origin, zone, metrics)
  WITH (key_order = 'unit, stamp', paths = 'metrics.* float8', preagg = 'basic');
CREATE INDEX dlr_facts_scope ON dlr_facts USING sift_scope (unit, stamp)
  WITH (base = 'dlr_facts_col', pairs = 'dlr_links(unit, band) using dlr_links_pkey',
        dims = 'origin, zone', measures = 'metrics.*');

CREATE FUNCTION dlr_check(p_sql text, p_expect_loops int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  j jsonb;
  p jsonb;
  d int;
  stored int;
  raw_g int := 0;
  lkp_loops int;
  lkp_mem bigint := 0;
  cur refcursor;
  rec record;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE dlr_want AS ' || p_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN pg18 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE dlr_got AS ' || p_sql INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE dlr_want EXCEPT ALL TABLE dlr_got)
    UNION ALL
    (TABLE dlr_got EXCEPT ALL TABLE dlr_want)
  ) delta;
  DROP TABLE dlr_want, dlr_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;

  p := j #> '{0,Plan}';
  stored := coalesce((SELECT sum((v #>> '{}')::int)
    FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') v), 0);
  IF pg18 THEN
    raw_g := coalesce((SELECT sum((v #>> '{}')::int)
      FROM jsonb_path_query(p, 'strict $.**.Sift.Granules.Scanned') v), 0);
  END IF;
  SELECT coalesce(max((v #>> '{}')::int), 0) INTO lkp_loops
    FROM jsonb_path_query(p, 'strict $.** ? (@."Relation Name" == "dlr_lkp")."Actual Loops"') v;

  IF stored < 1 OR (pg18 AND raw_g > 0) THEN
    RETURN format('BAD_STORED stored=%s raw=%s', stored, raw_g);
  END IF;
  IF lkp_loops <> p_expect_loops THEN
    RETURN format('BAD_LOOPS got=%s want=%s', lkp_loops, p_expect_loops);
  END IF;

  -- Lookup context must be freed before the first output row is fetched.
  OPEN cur NO SCROLL FOR EXECUTE p_sql;
  FETCH cur INTO rec;
  SELECT coalesce(sum(used_bytes), 0) INTO lkp_mem
    FROM pg_backend_memory_contexts
    WHERE name = 'sift agg scope lookup';
  CLOSE cur;
  IF lkp_mem <> 0 THEN
    RETURN format('LOOKUP_MEM_RETAINED bytes=%s', lkp_mem);
  END IF;

  RETURN 'ok';
END $$;

-- 1. Single period INNER JOIN lookup: loops = 1.
SELECT 'inner_1p', dlr_check($q$
  SELECT w.p, l.label, count(*), avg((f.metrics->>'amp')::float8)
  FROM (VALUES (1, DATE '2024-01-01', DATE '2024-02-01')) AS w(p, lo, hi)
  JOIN dlr_facts f ON f.stamp >= w.lo AND f.stamp < w.hi
  JOIN dlr_links s ON s.unit = f.unit AND s.band = 1
  JOIN dlr_lkp l ON l.origin = f.origin AND l.zone = f.zone
  GROUP BY w.p, l.label
$q$, 1);

-- 2. Three periods INNER JOIN lookup: lookup must still scan only once (loops = 1).
SELECT 'inner_3p', dlr_check($q$
  SELECT w.p, l.label, count(*), avg((f.metrics->>'amp')::float8)
  FROM (VALUES (1, DATE '2024-01-01', DATE '2024-02-01'),
               (2, DATE '2024-02-01', DATE '2024-03-01'),
               (3, DATE '2024-03-01', DATE '2024-04-01')) AS w(p, lo, hi)
  JOIN dlr_facts f ON f.stamp >= w.lo AND f.stamp < w.hi
  JOIN dlr_links s ON s.unit = f.unit AND s.band = 1
  JOIN dlr_lkp l ON l.origin = f.origin AND l.zone = f.zone
  GROUP BY w.p, l.label
$q$, 1);

-- 3. Three periods LEFT JOIN lookup with COALESCE: loops = 1 and exact parity.
DELETE FROM dlr_lkp WHERE origin = 0 AND zone = 9;
SELECT 'left_3p', dlr_check($q$
  SELECT w.p, coalesce(l.label, 'missing') AS lbl, count(*), avg((f.metrics->>'amp')::float8)
  FROM (VALUES (1, DATE '2024-01-01', DATE '2024-02-01'),
               (2, DATE '2024-02-01', DATE '2024-03-01'),
               (3, DATE '2024-03-01', DATE '2024-04-01')) AS w(p, lo, hi)
  JOIN dlr_facts f ON f.stamp >= w.lo AND f.stamp < w.hi
  JOIN dlr_links s ON s.unit = f.unit AND s.band = 1
  LEFT JOIN dlr_lkp l ON l.origin = f.origin AND l.zone = f.zone
  GROUP BY w.p, coalesce(l.label, 'missing')
$q$, 1);

-- 4. Outer rescan (LATERAL over 2 bands x 3 periods): lookup scans once per outer rescan (loops = 2), exact parity.
SELECT 'outer_rescan_2x3p', dlr_check($q$
  SELECT b.band, sub.p, sub.lbl, sub.n
  FROM (VALUES (1), (2)) AS b(band)
  CROSS JOIN LATERAL (
    SELECT w.p, coalesce(l.label, 'missing') AS lbl, count(*) AS n
    FROM (VALUES (1, DATE '2024-01-01', DATE '2024-02-01'),
                 (2, DATE '2024-02-01', DATE '2024-03-01'),
                 (3, DATE '2024-03-01', DATE '2024-04-01')) AS w(p, lo, hi)
    JOIN dlr_facts f ON f.stamp >= w.lo AND f.stamp < w.hi
    JOIN dlr_links s ON s.unit = f.unit AND s.band = b.band
    LEFT JOIN dlr_lkp l ON l.origin = f.origin AND l.zone = f.zone
    GROUP BY w.p, coalesce(l.label, 'missing')
  ) sub
$q$, 2);

DROP FUNCTION dlr_check(text, int);
DROP TABLE dlr_facts, dlr_lkp, dlr_links;
DROP EXTENSION pg_sift;
