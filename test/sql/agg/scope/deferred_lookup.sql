-- Deferred unique lookup joins over retained scope keys: stored scope aggregation
-- grouped by retained keys -> unique lookup join -> mergeable state combining.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dl_links (unit int NOT NULL, band int NOT NULL, PRIMARY KEY (band, unit));
INSERT INTO dl_links SELECT i, 1 FROM generate_series(1, 96) i;
INSERT INTO dl_links SELECT i, 2 FROM generate_series(32, 128) i;

CREATE TABLE dl_vocab (origin int, wire text, label text, PRIMARY KEY (origin, wire));
INSERT INTO dl_vocab VALUES
  (0, 'amp', 'A'), (0, 'hz', 'H'), (0, 'volt', 'V'),
  (1, 'amp', 'A'), (1, 'hz', 'H'), (1, 'volt', 'W');

CREATE TABLE dl_wire_only (wire text PRIMARY KEY, label text);
INSERT INTO dl_wire_only VALUES ('amp', 'A'), ('hz', 'A'), ('volt', NULL);

CREATE TABLE dl_dim_pair (origin int, zone int, bucket text, PRIMARY KEY (origin, zone));
INSERT INTO dl_dim_pair VALUES
  (0, 0, 'X'), (0, 1, 'X'), (0, 2, 'Y'), (1, 0, 'Y'), (1, 1, NULL);

CREATE TABLE dl_nonuniq (origin int, wire text, label text);
INSERT INTO dl_nonuniq VALUES (0, 'amp', 'A1'), (0, 'amp', 'A2');

CREATE TABLE dl_pulses (
  seq int PRIMARY KEY,
  unit int NOT NULL,
  stamp date NOT NULL,
  origin int NOT NULL,
  zone int,
  metrics jsonb
);
INSERT INTO dl_pulses
SELECT i, 1 + i % 128, DATE '2010-01-01' + (i / 128) % 60,
       (i / 128 / 3) % 2, i / 128 % 4,
       jsonb_build_object('amp', i % 11, 'hz', i % 8) ||
       CASE WHEN i % 7 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('volt', (i + 8) % 11) END
FROM generate_series(0, 4095) i;
VACUUM (FREEZE, ANALYZE) dl_links, dl_vocab, dl_wire_only, dl_dim_pair, dl_nonuniq, dl_pulses;

CREATE INDEX dl_links_log ON dl_links USING sift_col (unit, band) WITH (track_changes = 'ctid');
CREATE INDEX dl_pulses_col ON dl_pulses USING sift_col (seq, unit, stamp, origin, zone, metrics)
  WITH (key_order = 'unit, stamp', paths = 'metrics.* float8', buckets = 'metrics.*: [6.0, 8.0]', preagg = 'basic');
CREATE INDEX dl_pulses_band ON dl_pulses USING sift_scope (unit, stamp)
  WITH (base = 'dl_pulses_col', pairs = 'dl_links(unit, band) using dl_links_pkey',
        dims = 'origin, zone', measures = 'metrics.*: [6.0, 8.0]');

CREATE FUNCTION dl_check(q text, expect_stored boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  p jsonb;
  n jsonb;
  d int;
  stored int;
  raw int;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE dl_want AS ' || q;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE dl_got AS ' || q INTO p;

  SELECT count(*) INTO d FROM (
    (TABLE dl_want EXCEPT ALL TABLE dl_got)
    UNION ALL
    (TABLE dl_got EXCEPT ALL TABLE dl_want)
  ) delta;
  n := p #> '{0,Plan}';
  stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(n, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
  raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(n, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
  DROP TABLE dl_want, dl_got;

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

-- 1. Aligned whole-month LEFT JOIN on (origin, map key)
SELECT dl_check($q$
  SELECT d.label, count(*) n, avg((v #>> '{}')::float8) mean,
         count(*) FILTER (WHERE (v #>> '{}')::float8 >= 8.0) high
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS aligned_direct;

-- 2. Partial-month (edge) window
SELECT dl_check($q$
  SELECT d.label, count(*) n, avg((v #>> '{}')::float8) mean,
         count(*) FILTER (WHERE (v #>> '{}')::float8 >= 8.0) high
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-10' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS edge_direct;

-- 3. Single-key map_each lookup without fact dim (!has_dim_usage) + COALESCE NULL semantics
SELECT dl_check($q$
  SELECT coalesce(w.label, 'unmatched') lbl, count(*) n, avg((v #>> '{}')::float8) mean
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_wire_only w ON w.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS wire_only_left;

-- 4. Composite fact-dim lookup (origin, zone) without map_each
SELECT dl_check($q$
  SELECT p.bucket, count(*) n, avg((metrics->>'amp')::float8) mean
  FROM dl_pulses JOIN dl_links USING (unit)
  LEFT JOIN dl_dim_pair p ON p.origin = dl_pulses.origin AND p.zone = dl_pulses.zone
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS composite_dim_lookup;

-- 5. Colliding, unmatched, and matched-NULL labels
UPDATE dl_vocab SET label = 'A' WHERE wire = 'hz';
DELETE FROM dl_vocab WHERE wire = 'volt' AND origin = 0;
UPDATE dl_vocab SET label = NULL WHERE wire = 'volt';

SELECT dl_check($q$
  SELECT d.label, count(*) n, avg((v #>> '{}')::float8) mean,
         count(*) FILTER (WHERE (v #>> '{}')::float8 >= 8.0) high
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS collision_left;

-- 6. INNER JOIN drops unmatched (0, 'volt') and keeps matched NULL (1, 'volt')
SELECT dl_check($q$
  SELECT d.label, count(*) n, sum((v #>> '{}')::float8) s
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  INNER JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS collision_inner;

-- 7. Ungrouped INNER JOIN with 0 matching lookup rows emits 1 zero row
SELECT dl_check($q$
  SELECT count(*) n, avg((v #>> '{}')::float8) mean
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  INNER JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
    AND d.label = 'NO_SUCH_LABEL'
$q$, true) AS inner_empty_ungrouped;

-- 8. COUNT(DISTINCT) collision counterexample: must NOT combine per-key COUNT(DISTINCT)
SELECT dl_check($q$
  SELECT d.label, count(DISTINCT seq) n, count(DISTINCT unit) inputs
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, false) AS distinct_collision_exact;

-- 9. Non-unique lookup table must NOT take deferred lookup
SELECT dl_check($q$
  SELECT d.label, count(*) n
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_nonuniq d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, false) AS nonuniq_exact;

-- 10. Pending dirty membership revocation + fact insert
DELETE FROM dl_links WHERE band = 1 AND unit = 45;
INSERT INTO dl_pulses VALUES (20000, 12, '2010-01-17', 0, 1, '{"amp":8,"hz":3}');

SELECT dl_check($q$
  SELECT d.label, count(*) n, avg((v #>> '{}')::float8) mean,
         count(*) FILTER (WHERE (v #>> '{}')::float8 >= 8.0) high
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = 1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1
$q$, true) AS dirty_direct;

-- 11. Prepared statement sees live lookup updates on re-execution
PREPARE dl_prep(int) AS
  SELECT d.label, count(*) n
  FROM dl_pulses JOIN dl_links USING (unit)
  CROSS JOIN LATERAL jsonb_each(metrics) m(k, v)
  LEFT JOIN dl_vocab d ON d.origin = dl_pulses.origin AND d.wire = k
  WHERE band = $1 AND stamp >= '2010-01-01' AND stamp < '2010-02-01'
  GROUP BY 1 ORDER BY 1 NULLS LAST;
EXECUTE dl_prep(1);
UPDATE dl_vocab SET label = 'Z' WHERE origin = 0 AND wire = 'amp';
EXECUTE dl_prep(1);
DEALLOCATE dl_prep;

DROP FUNCTION dl_check(text, boolean);
DROP TABLE dl_pulses, dl_nonuniq, dl_dim_pair, dl_wire_only, dl_vocab, dl_links;
DROP EXTENSION pg_sift;
