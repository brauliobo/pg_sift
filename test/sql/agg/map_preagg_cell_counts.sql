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
  vexpr text := CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'v::float8' ELSE '(v #>> ''{}'')::float8' END;
  blks bigint;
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
      SELECT slot, lid, k, avg(%5$s), count(DISTINCT seq) n, count(DISTINCT port) inputs
      FROM active CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1, 2, 3$q$,
      t.lo, t.hi,
      CASE t.label WHEN 'inside' THEN DATE '2012-06-01'
                   WHEN 'one_edge' THEN DATE '2012-03-01'
                   ELSE t.lo + 60 END,
      t.hi + 61, vexpr);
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

    EXECUTE 'PREPARE probe_q AS ' || q;
    EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE probe_q' INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) INTO blks
    FROM pg_class WHERE relnamespace = 'cell_counts_reg'::regnamespace;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE probe_q' INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) - blks INTO blks
    FROM pg_class WHERE relnamespace = 'cell_counts_reg'::regnamespace;
    DEALLOCATE probe_q;
    p := j#>'{0,Plan}';
    IF (p->>'Custom Plan Provider') IS DISTINCT FROM 'Sift Aggregate' OR (p->>'Actual Loops')::int <> 1 THEN
      RAISE EXCEPTION 'Expected Sift Aggregate %/%', t.label, variant;
    END IF;
    g := p#>'{Sift,Granules}';
    INSERT INTO cal_checks VALUES (
      t.label, variant,
      blks::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      (SELECT w.slug FROM sift.explain_why(q) w
       WHERE w.arm = 'sift_preagg' AND w.slug = 'derived_shape' LIMIT 1)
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
      CASE WHEN variant IN ('base', 'day') OR (variant = 'month' AND label IN ('edge', 'one_edge'))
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
       count(*) FILTER (WHERE variant = 'month' AND label IN ('edge', 'one_edge') AND stored = 0 AND raw > 0 AND reason = 'derived_shape') AS partial_rejected,
       count(*) FILTER (WHERE variant = 'month' AND label IN ('inside', 'months') AND stored > 0 AND raw = 0) AS month_covered,
       count(*) FILTER (WHERE variant = 'day' AND stored = 0 AND raw > 0) AS day_dense_raw
FROM cal_checks;

ROLLBACK;

-- External base SEC_ZONES (wide table pushes SEC_ZONES out of part header):
-- join-hull proof still succeeds via bounded per-part zone cache so rejected summaries stay cheap.
CREATE UNLOGGED TABLE wide_waves(
  seq int PRIMARY KEY, port int, bank int, lane int, pin int, signal jsonb,
  p1 int, p2 int, p3 int, p4 int, p5 int, p6 int, p7 int, p8 int
);
INSERT INTO wide_waves(seq, port, bank, lane, pin, signal)
SELECT i, i / 4, i % 8, i % 29, i % 31, jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;
CREATE UNLOGGED TABLE wide_pins(port int PRIMARY KEY, lid int);
INSERT INTO wide_pins SELECT i, i % 5 FROM generate_series(0, 4095, 24) i;
VACUUM (FREEZE, ANALYZE) wide_waves, wide_pins;
CREATE INDEX wide_col ON wide_waves USING sift_col(seq, port, bank, lane, pin, signal, p1, p2, p3, p4, p5, p6, p7, p8)
WITH (key_order='port', paths='signal.* float8', preagg='off');

BEGIN;
CREATE TEMP TABLE wide_checks(
  label text, variant text, touched int, raw int, stored int, reason text,
  PRIMARY KEY (label, variant)
);
CREATE FUNCTION probe_wide(variant text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  t record;
  q text;
  j jsonb;
  p jsonb;
  g jsonb;
  vexpr text := CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'v::float8' ELSE '(v #>> ''{}'')::float8' END;
  blks bigint;
BEGIN
  FOR t IN SELECT * FROM (VALUES
    ('many',    'lid, k', 'JOIN wide_pins USING (port)', '',             '1, 2'),
    ('narrow',  'lid, k', 'JOIN wide_pins USING (port)', 'WHERE bank=1', '1, 2'),
    ('covered', 'k',      '',                            '',             '1')
  ) x(label, dims, rel, pred, keys) LOOP
    q := format(
      'SELECT %s, avg(%s), count(DISTINCT seq) n, count(DISTINCT port) inputs '
      'FROM wide_waves %s CROSS JOIN LATERAL jsonb_each(signal) t(k, v) %s GROUP BY %s',
      t.dims, vexpr, t.rel, t.pred, t.keys
    );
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
      RAISE EXCEPTION 'Wide parity mismatch %/%', t.label, variant;
    END IF;
    DROP TABLE got, wanted;
    EXECUTE 'PREPARE probe_q AS ' || q;
    EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE probe_q' INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) INTO blks
    FROM pg_class WHERE relnamespace = 'cell_counts_reg'::regnamespace;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE probe_q' INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) - blks INTO blks
    FROM pg_class WHERE relnamespace = 'cell_counts_reg'::regnamespace;
    DEALLOCATE probe_q;
    p := j#>'{0,Plan}';
    g := p#>'{Sift,Granules}';
    INSERT INTO wide_checks VALUES (
      t.label, variant,
      blks::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      p#>>'{Sift,Derived Coverage,Fallback Reason}'
    );
  END LOOP;
END $$;

DO $$ BEGIN PERFORM probe_wide('base'); END $$;
CREATE INDEX w_one ON wide_waves USING sift_preagg(port, bank)
WITH (base='wide_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
CREATE INDEX w_two ON wide_waves USING sift_preagg(port, lane)
WITH (base='wide_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
CREATE INDEX w_three ON wide_waves USING sift_preagg(port, bank, lane, pin)
WITH (base='wide_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
CREATE INDEX w_four ON wide_waves USING sift_preagg(port, pin)
WITH (base='wide_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
DO $$ BEGIN PERFORM probe_wide('multiple'); END $$;

DO $$
DECLARE
  bad text;
BEGIN
  IF (SELECT count(*) FROM wide_checks) <> 6 OR EXISTS (
    SELECT FROM wide_checks WHERE
      (variant = 'base' AND (stored <> 0 OR raw <= 0)) OR
      (variant = 'multiple' AND label = 'covered' AND (raw = 0 OR stored <> 1 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw')) OR
      (variant = 'multiple' AND label = 'many' AND (stored <> 0 OR raw <= 0 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw')) OR
      (variant = 'multiple' AND label = 'narrow' AND (stored <> 0 OR raw <= 0 OR reason IS DISTINCT FROM 'no_matching_cube'))
  ) THEN
    RAISE EXCEPTION 'Unexpected routing/fallback in wide_checks';
  END IF;
  SELECT string_agg(c.label || '(' || c.touched || '>' || (b.touched + 18) || ')', ', ' ORDER BY c.label)
  INTO bad
  FROM wide_checks c JOIN wide_checks b USING (label)
  WHERE b.variant = 'base' AND c.variant = 'multiple' AND c.label <> 'covered'
    AND c.touched > b.touched + 18;
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'External SEC_ZONES rejected summaries read excess buffers: %', bad;
  END IF;
END $$;

SELECT count(*) AS wide_matched,
       count(*) FILTER (WHERE variant = 'multiple' AND label = 'covered' AND stored = 1 AND raw > 0) AS wide_dense_raw,
       count(*) FILTER (WHERE variant = 'multiple' AND label <> 'covered' AND stored = 0 AND raw > 0 AND reason IN ('cube_cost_exceeds_raw', 'no_matching_cube')) AS wide_rejected
FROM wide_checks;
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
