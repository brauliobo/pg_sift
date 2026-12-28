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

CREATE SCHEMA signal_io_reg;
SET search_path=signal_io_reg, public;

CREATE UNLOGGED TABLE waves(seq int PRIMARY KEY, port int, bank int, lane int, pin int, signal jsonb);
INSERT INTO waves
SELECT i, i / 4, i % 8, i % 29, i % 31, jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;

CREATE UNLOGGED TABLE pins(port int PRIMARY KEY, lid int);
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 4095, 24) i;

VACUUM (FREEZE, ANALYZE) waves, pins;

CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, lane, pin, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

BEGIN;
CREATE TEMP TABLE checks(
  label text, variant text, touched int, raw int, stored int, reason text,
  PRIMARY KEY (label, variant)
);

CREATE FUNCTION probe(variant text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  t record;
  q text;
  j jsonb;
  p jsonb;
  g jsonb;
BEGIN
  FOR t IN SELECT * FROM (VALUES
    ('many',    'lid, k', 'JOIN pins USING (port)', '',             '1, 2'),
    ('narrow',  'lid, k', 'JOIN pins USING (port)', 'WHERE bank=1', '1, 2'),
    ('covered', 'k',      '',                       '',             '1')
  ) x(label, dims, rel, pred, keys) LOOP
    q := format(
      'SELECT %s, avg(v::float8), count(DISTINCT seq) n, count(DISTINCT port) inputs '
      'FROM waves %s CROSS JOIN LATERAL jsonb_each_text(signal) t(k, v) %s GROUP BY %s',
      t.dims, t.rel, t.pred, t.keys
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
      RAISE EXCEPTION 'Parity mismatch %/%', t.label, variant;
    END IF;
    DROP TABLE got, wanted;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    p := j#>'{0,Plan}';
    IF (p->>'Custom Plan Provider') IS DISTINCT FROM 'Sift Aggregate' OR (p->>'Actual Loops')::int <> 1 THEN
      RAISE EXCEPTION 'Expected Sift Aggregate %/%', t.label, variant;
    END IF;
    g := p#>'{Sift,Granules}';
    INSERT INTO checks VALUES (
      t.label, variant,
      (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      p#>>'{Sift,Derived Coverage,Fallback Reason}'
    );
  END LOOP;
END $$;

DO $$ BEGIN PERFORM probe('base'); END $$;

CREATE INDEX one ON waves USING sift_preagg(port, bank)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
DO $$ BEGIN PERFORM probe('single'); END $$;

CREATE INDEX two ON waves USING sift_preagg(port, lane)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
CREATE INDEX three ON waves USING sift_preagg(port, bank, lane, pin)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
CREATE INDEX four ON waves USING sift_preagg(port, pin)
WITH (base='waves_col', unnest='signal.*', measures='avg(value), count(distinct seq), count(distinct port), per_fact', granularity='granule');
DO $$ BEGIN PERFORM probe('multiple'); END $$;

DO $$
DECLARE
  bad text;
BEGIN
  IF (SELECT count(*) FROM checks) <> 9 OR EXISTS (
    SELECT FROM checks WHERE raw + stored = 0 OR
      (variant = 'base' AND (stored <> 0 OR raw = 0)) OR
      (variant <> 'base' AND label = 'covered' AND (raw = 0 OR stored <> 1 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw')) OR
      (variant <> 'base' AND label <> 'covered' AND (label = 'many' OR variant = 'single') AND (stored <> 0 OR raw = 0 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw')) OR
      (variant = 'multiple' AND label = 'narrow' AND (stored <> 0 OR raw = 0 OR reason IS DISTINCT FROM 'no_matching_cube'))
  ) THEN
    RAISE EXCEPTION 'Unexpected routing/fallback in checks';
  END IF;
  SELECT string_agg(c.label || '/' || c.variant || '(' || c.touched || '>' ||
                    (b.touched + 2 * b.raw + CASE WHEN c.variant = 'single' THEN 4 ELSE 16 END) || ')',
                    ', ' ORDER BY c.label, c.variant)
  INTO bad
  FROM checks c JOIN checks b USING (label)
  WHERE b.variant = 'base' AND c.variant <> 'base' AND c.label <> 'covered'
    AND c.touched > b.touched + 2 * b.raw + CASE WHEN c.variant = 'single' THEN 4 ELSE 16 END;
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'Excess execution buffer reads on unused summaries: %', bad;
  END IF;
END $$;

SELECT count(*) AS matched,
       count(*) FILTER (WHERE variant <> 'base' AND label = 'covered' AND stored = 1 AND raw > 0) AS covered_dense_raw,
       count(*) FILTER (WHERE variant <> 'base' AND label <> 'covered' AND stored = 0 AND raw > 0 AND reason IN ('cube_cost_exceeds_raw', 'no_matching_cube')) AS rejected_raw
FROM checks;

ROLLBACK;

RESET search_path;
DROP SCHEMA signal_io_reg CASCADE;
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
