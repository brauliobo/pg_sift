SET client_min_messages=warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET sift.async_maintenance=off;
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='32MB';
SET maintenance_work_mem='96MB';

CREATE SCHEMA cell_counts_reg;
SET search_path=cell_counts_reg, public;

CREATE UNLOGGED TABLE waves(seq int PRIMARY KEY, port int, bank int, lane int, pin int, retired int, stamp date, signal jsonb);
INSERT INTO waves
SELECT i, i / 128, i % 8, i % 29, i % 31, NULL,
  DATE '2012-01-15' + CASE WHEN i % 7 = 0 THEN 45 ELSE (i % 32) + 60 * (i % 2) END,
  jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 4095) i;

CREATE UNLOGGED TABLE pins(port int PRIMARY KEY, lid int);
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 31) i;

VACUUM (FREEZE, ANALYZE) pins;
VACUUM (FREEZE, ANALYZE) waves;

CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, lane, pin, retired, stamp, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

BEGIN;
CREATE TEMP TABLE cal_checks(
  label text, variant text, touched int, raw int, stored int, reason text,
  PRIMARY KEY (label, variant)
);

CREATE FUNCTION probe_cal(variant text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  t record;
  q text;
  j jsonb;
  p jsonb;
  g jsonb;
BEGIN
  FOR t IN SELECT * FROM (VALUES
    ('edge',     DATE '2012-01-15', DATE '2012-02-15'),
    ('one_edge', DATE '2012-01-15', DATE '2012-02-29'),
    ('inside',   DATE '2012-01-13', DATE '2012-04-16'),
    ('months',   DATE '2012-01-01', DATE '2012-02-29')
  ) x(label, lo, hi) LOOP
    q := format($q$WITH hubs AS MATERIALIZED (SELECT * FROM pins), active AS NOT MATERIALIZED (
      SELECT 1 slot, seq, port, lid, signal FROM waves JOIN hubs USING (port)
      WHERE retired IS NULL AND stamp BETWEEN %1$L AND %2$L UNION ALL
      SELECT 2 slot, seq, port, lid, signal FROM waves JOIN hubs USING (port)
      WHERE retired IS NULL AND stamp BETWEEN %3$L AND %4$L)
      SELECT slot, lid, k, avg(v::float8), count(DISTINCT seq) n, count(DISTINCT port) inputs
      FROM active CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1, 2, 3$q$,
      t.lo, t.hi,
      CASE t.label WHEN 'inside' THEN DATE '2012-06-01'
                   WHEN 'one_edge' THEN DATE '2012-03-01'
                   ELSE t.lo + 60 END,
      t.hi + 61);
    SET LOCAL sift.enable_agg=off;
    SET LOCAL sift.enable_col_scan=off;
    SET LOCAL sift.enable_scan=off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg=on;
    SET LOCAL sift.enable_col_scan=on;
    SET LOCAL sift.enable_scan=on;
    EXECUTE 'CREATE TEMP TABLE got AS ' || q;
    IF NOT EXISTS (TABLE wanted) OR EXISTS (
      (TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)
    ) THEN
      RAISE EXCEPTION 'Parity mismatch %/%', t.label, variant;
    END IF;
    DROP TABLE got, wanted;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    p := j#>'{0,Plan}';
    IF (p->>'Custom Plan Provider') IS DISTINCT FROM 'Sift Aggregate' OR (p->>'Actual Loops')::int <> 1 THEN
      RAISE EXCEPTION 'Expected Sift Aggregate %/%', t.label, variant;
    END IF;
    g := p#>'{Sift,Granules}';
    INSERT INTO cal_checks VALUES (
      t.label, variant,
      (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      p#>>'{Sift,Derived Coverage,Fallback Reason}'
    );
  END LOOP;
END $$;

DO $$ BEGIN PERFORM probe_cal('base'); END $$;

CREATE INDEX m_preagg ON waves USING sift_preagg(port, date_trunc('month', stamp::timestamp), bank)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_cal('month'); END $$;
DROP INDEX m_preagg;

CREATE INDEX d_preagg ON waves USING sift_preagg(port, stamp, bank)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_cal('day'); END $$;

DO $$
DECLARE
  bad text;
BEGIN
  IF (SELECT count(*) FROM cal_checks) <> 12 OR EXISTS (
    SELECT FROM cal_checks WHERE
      CASE WHEN variant = 'base' OR (variant = 'month' AND label IN ('edge', 'one_edge'))
           THEN raw <= 0 OR stored <> 0
           ELSE raw <> 0 OR stored <= 0 END
  ) THEN
    RAISE EXCEPTION 'Unexpected routing/coverage in cal_checks';
  END IF;
  SELECT string_agg(c.label || '(' || c.touched || '>' || (b.touched + 1) || ')', ', ' ORDER BY c.label)
  INTO bad
  FROM cal_checks c JOIN cal_checks b USING (label)
  WHERE b.variant = 'base' AND c.variant = 'month' AND c.label IN ('edge', 'one_edge')
    AND c.touched > b.touched + 1;
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'Crossed partial months touched extra buffers: %', bad;
  END IF;
END $$;

SELECT count(*) AS matched,
       count(*) FILTER (WHERE variant = 'month' AND label IN ('edge', 'one_edge') AND stored = 0 AND raw > 0 AND reason = 'no_matching_cube') AS partial_rejected,
       count(*) FILTER (WHERE variant = 'month' AND label IN ('inside', 'months') AND stored > 0 AND raw = 0) AS month_covered,
       count(*) FILTER (WHERE variant = 'day' AND stored > 0 AND raw = 0) AS day_covered
FROM cal_checks;

ROLLBACK;

RESET search_path;
DROP SCHEMA cell_counts_reg CASCADE;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
