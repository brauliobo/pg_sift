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

CREATE SCHEMA partial_cost_reg;
SET search_path=partial_cost_reg, public;

-- Part 1: (port, stamp, bank) daily summary with partial date windows + sparse key join
-- (spread vetoes at plan time including folded no-payload join; compact stays stored).
CREATE UNLOGGED TABLE waves(seq int PRIMARY KEY, port int, bank int, retired int, stamp date, signal jsonb);
INSERT INTO waves
SELECT i, i / 4, i % 8, NULL,
  DATE '2012-01-15' + i % 367,
  jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;
CREATE UNLOGGED TABLE pins(port int PRIMARY KEY, lid int);
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 4094, 24) i UNION ALL SELECT 4095, 0;
VACUUM (FREEZE, ANALYZE) pins, waves;
CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, retired, stamp, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

CREATE TEMP TABLE partial_checks(
  label text, variant text, touched int, raw int, stored int, reason text, refused bool,
  PRIMARY KEY (label, variant)
);

CREATE FUNCTION probe_partial(variant text) RETURNS void LANGUAGE plpgsql AS $$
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
    ('edge',   DATE '2012-01-15', DATE '2012-02-15'),
    ('narrow', DATE '2012-01-15', DATE '2012-01-16'),
    ('wide',   DATE '2012-01-13', DATE '2012-04-16'),
    ('folded', DATE '2012-01-15', DATE '2012-02-15')
  ) x(label, lo, hi) LOOP
    q := format($q$WITH hubs AS MATERIALIZED (SELECT * FROM pins), active AS NOT MATERIALIZED (
      SELECT 1 slot, seq, port, lid, signal FROM waves JOIN hubs USING (port)
      WHERE retired IS NULL AND stamp BETWEEN %1$L AND %2$L UNION ALL
      SELECT 2 slot, seq, port, lid, signal FROM waves JOIN hubs USING (port)
      WHERE retired IS NULL AND stamp BETWEEN %3$L AND %4$L)
      SELECT slot, %5$sk, avg(%7$s), count(DISTINCT seq) n, count(DISTINCT port) inputs
      FROM active CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1, 2%6$s$q$,
      t.lo, t.hi,
      CASE t.label WHEN 'wide' THEN DATE '2012-06-01' ELSE t.lo + 60 END,
      t.hi + 61,
      CASE t.label WHEN 'folded' THEN '' ELSE 'lid, ' END,
      CASE t.label WHEN 'folded' THEN '' ELSE ', 3' END,
      vexpr);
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
      RAISE EXCEPTION 'Partial parity mismatch %/%', t.label, variant;
    END IF;
    DROP TABLE got, wanted;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) INTO blks
    FROM pg_class WHERE relnamespace = 'partial_cost_reg'::regnamespace;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') ' || q INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) - blks INTO blks
    FROM pg_class WHERE relnamespace = 'partial_cost_reg'::regnamespace;
    p := j#>'{0,Plan}';
    IF (p->>'Custom Plan Provider') IS DISTINCT FROM 'Sift Aggregate' OR (p->>'Actual Loops')::int <> 1 THEN
      RAISE EXCEPTION 'Expected Sift Aggregate %/%', t.label, variant;
    END IF;
    g := p#>'{Sift,Granules}';
    INSERT INTO partial_checks VALUES (
      t.label, variant,
      blks::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      p#>>'{Sift,Derived Coverage,Fallback Reason}',
      CASE WHEN current_setting('server_version_num')::int >= 180000
           THEN jsonb_path_exists(j, '$[0]."Sift Refusals"[*] ? (@."Slug" == "cost" && @."Candidate Index" == "daily")')
           ELSE NULL END
    );
  END LOOP;
END $$;

DO $$ BEGIN PERFORM probe_partial('spread_raw'); END $$;
CREATE INDEX daily ON waves USING sift_preagg(port, stamp, bank)
WITH (base='waves_col', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_partial('spread_daily'); END $$;

DROP INDEX daily, waves_col;
TRUNCATE waves, pins;
INSERT INTO waves
SELECT i, i / 512, i / 512 % 8, NULL,
  DATE '2012-01-15' + i / 128,
  jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 31) i;
VACUUM (FREEZE, ANALYZE) pins, waves;
CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, retired, stamp, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

DO $$ BEGIN PERFORM probe_partial('compact_raw'); END $$;
CREATE INDEX daily ON waves USING sift_preagg(port, stamp, bank)
WITH (base='waves_col', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_partial('compact_daily'); END $$;

DO $$
DECLARE
  bad text;
BEGIN
  IF (SELECT count(*) FROM partial_checks) <> 16 OR EXISTS (
    SELECT FROM partial_checks WHERE raw + stored = 0 OR
      (variant IN ('spread_raw', 'compact_raw') AND (stored <> 0 OR raw = 0)) OR
      (variant = 'compact_daily' AND (stored = 0 OR raw <> 0)) OR
      (variant = 'spread_daily' AND (stored <> 0 OR raw = 0 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw' OR
        (current_setting('server_version_num')::int >= 180000 AND NOT refused)))
  ) THEN
    RAISE EXCEPTION 'Unexpected routing/fallback in partial_checks';
  END IF;
  SELECT string_agg(c.label || '(' || c.touched || '>' || (b.touched + 8) || ')', ', ' ORDER BY c.label)
  INTO bad
  FROM partial_checks c JOIN partial_checks b USING (label)
  WHERE b.variant = 'spread_raw' AND c.variant = 'spread_daily'
    AND c.touched > b.touched + 8;
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'Excess buffer reads on rejected partial-date daily cubes: %', bad;
  END IF;
END $$;

SELECT count(*) AS partial_matched,
       count(*) FILTER (WHERE variant = 'spread_daily' AND stored = 0 AND raw > 0 AND reason = 'cube_cost_exceeds_raw' AND (current_setting('server_version_num')::int < 180000 OR refused)) AS partial_rejected,
       count(*) FILTER (WHERE variant = 'compact_daily' AND stored > 0 AND raw = 0) AS compact_stored
FROM partial_checks;

-- Part 2: (stamp, port, bank) leading-date daily summary across payload join,
-- key-only join, and IN membership (spread rejects pre-open; selective stays stored).
DROP INDEX daily, waves_col;
TRUNCATE waves, pins;
INSERT INTO waves
SELECT i, i / 4, i % 8, NULL,
  DATE '2012-01-15' + i % 367,
  jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 4094, 24) i UNION ALL SELECT 4095, 0;
VACUUM (FREEZE, ANALYZE) pins, waves;
CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, retired, stamp, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

CREATE TEMP TABLE folded_checks(
  label text, variant text, touched int, raw int, stored int, reason text,
  PRIMARY KEY (label, variant)
);

CREATE FUNCTION probe_folded(variant text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  arm text;
  item record;
  q text;
  j jsonb;
  p jsonb;
  g jsonb;
  vexpr text := CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'v::float8' ELSE '(v #>> ''{}'')::float8' END;
  blks bigint;
BEGIN
  FOR item IN SELECT * FROM (VALUES
    ('payload',    'lid, ', 'JOIN hubs USING (port)', '',                                 ', 3'),
    ('key_only',   '',      'JOIN hubs USING (port)', '',                                 ''),
    ('membership', '',      '',                       'port IN (SELECT port FROM hubs) AND ', '')
  ) x(label, payload, relation, pred, grouping) LOOP
    arm := format('SELECT %%s slot, seq, port, %ssignal FROM waves %s
      WHERE %sretired IS NULL AND stamp BETWEEN DATE %%L AND DATE %%L',
      item.payload, item.relation, item.pred);
    q := format($q$WITH hubs AS MATERIALIZED (SELECT * FROM pins), active AS NOT MATERIALIZED (
      %s UNION ALL %s)
      SELECT slot, %sk, avg(%s), count(DISTINCT seq) n, count(DISTINCT port) inputs
      FROM active CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1, 2%s$q$,
      format(arm, 1, '2012-01-15', '2012-02-15'),
      format(arm, 2, '2012-03-15', '2012-04-16'),
      item.payload, vexpr, item.grouping);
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
      RAISE EXCEPTION 'Folded parity mismatch %/%', item.label, variant;
    END IF;
    DROP TABLE got, wanted;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) INTO blks
    FROM pg_class WHERE relnamespace = 'partial_cost_reg'::regnamespace;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    SELECT coalesce(sum(pg_stat_get_xact_blocks_fetched(oid)), 0) - blks INTO blks
    FROM pg_class WHERE relnamespace = 'partial_cost_reg'::regnamespace;
    p := j#>'{0,Plan}';
    IF (p->>'Custom Plan Provider') IS DISTINCT FROM 'Sift Aggregate' OR (p->>'Actual Loops')::int <> 1 THEN
      RAISE EXCEPTION 'Expected Sift Aggregate %/%', item.label, variant;
    END IF;
    g := p#>'{Sift,Granules}';
    INSERT INTO folded_checks VALUES (
      item.label, variant,
      blks::int,
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      p#>>'{Sift,Derived Coverage,Fallback Reason}'
    );
  END LOOP;
END $$;

DO $$ BEGIN PERFORM probe_folded('spread_raw'); END $$;
CREATE INDEX daily ON waves USING sift_preagg(stamp, port, bank)
WITH (base='waves_col', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_folded('spread_daily'); END $$;

DROP INDEX daily, waves_col;
TRUNCATE waves, pins;
INSERT INTO waves
SELECT i, i / 32, i / 8 % 8, NULL,
  DATE '2012-01-15' + i / 8 % 367,
  jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 510, 12) i UNION ALL SELECT 511, 0;
VACUUM (FREEZE, ANALYZE) pins, waves;
CREATE INDEX waves_col ON waves USING sift_col(seq, port, bank, retired, stamp, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');

DO $$ BEGIN PERFORM probe_folded('selective_raw'); END $$;
CREATE INDEX daily ON waves USING sift_preagg(stamp, port, bank)
WITH (base='waves_col', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule') WHERE retired IS NULL;
DO $$ BEGIN PERFORM probe_folded('selective_daily'); END $$;

DO $$
DECLARE
  bad text;
BEGIN
  IF (SELECT count(*) FROM folded_checks) <> 12 OR EXISTS (
    SELECT FROM folded_checks WHERE raw + stored = 0 OR
      (variant IN ('spread_raw', 'selective_raw') AND (stored <> 0 OR raw = 0)) OR
      (variant = 'selective_daily' AND (stored = 0 OR raw <> 0)) OR
      (variant = 'spread_daily' AND (stored <> 0 OR raw = 0 OR reason IS DISTINCT FROM 'cube_cost_exceeds_raw'))
  ) THEN
    RAISE EXCEPTION 'Unexpected routing/fallback in folded_checks';
  END IF;
  SELECT string_agg(c.label || '(' || c.touched || '>' || (b.touched + 8) || ')', ', ' ORDER BY c.label)
  INTO bad
  FROM folded_checks c JOIN folded_checks b USING (label)
  WHERE b.variant = 'spread_raw' AND c.variant = 'spread_daily'
    AND c.touched > b.touched + 8;
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'Excess buffer reads on rejected folded daily cubes: %', bad;
  END IF;
END $$;

SELECT count(*) AS folded_matched,
       count(*) FILTER (WHERE variant = 'spread_daily' AND stored = 0 AND raw > 0 AND reason = 'cube_cost_exceeds_raw') AS folded_rejected,
       count(*) FILTER (WHERE variant = 'selective_daily' AND stored > 0 AND raw = 0) AS selective_stored
FROM folded_checks;

DROP TABLE partial_checks, folded_checks;
RESET search_path;
DROP SCHEMA partial_cost_reg CASCADE;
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
