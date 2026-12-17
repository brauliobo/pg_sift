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

CREATE SCHEMA map_partial_win_reg;
SET search_path=map_partial_win_reg, public;

CREATE UNLOGGED TABLE nodes(node int PRIMARY KEY, group_id int);
INSERT INTO nodes SELECT i, i % 3 FROM generate_series(0, 15) i;

CREATE UNLOGGED TABLE labels(ch int, metric text, tag text, PRIMARY KEY (ch, metric));
INSERT INTO labels VALUES
  (0, 'alpha', 'A'), (0, 'beta', 'B'), (0, 'gamma', 'G'),
  (1, 'alpha', 'A'), (1, 'beta', 'A'), (1, 'gamma', NULL);

CREATE UNLOGGED TABLE readings(
  seq int PRIMARY KEY,
  node int,
  stamp date,
  ch int,
  zone int,
  vals jsonb
);
INSERT INTO readings
SELECT i,
  i / 1024,
  DATE '2014-01-01' + ((i / 8) % 64) + 365 * ((i / 512) % 2),
  (i / 8) % 2,
  (i / 8) % 3,
  jsonb_build_object('alpha', i % 11, 'beta', i % 8, 'gamma', (i + 8) % 11)
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) nodes, labels, readings;

CREATE INDEX readings_col ON readings USING sift_col(seq, node, stamp, ch, zone, vals)
WITH (key_order='node,stamp', paths='vals.* float8', buckets='vals.*: [6.0, 8.0]', preagg='off');

CREATE TEMP TABLE probe_res(
  stage text PRIMARY KEY,
  plan_src text,
  actual_src text,
  raw int,
  stored int,
  month_fetches bigint,
  shape_refusals int
);

CREATE FUNCTION probe_stage(p_stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text := $q$
    WITH sel AS MATERIALIZED (SELECT * FROM nodes),
    win AS NOT MATERIALIZED (
      SELECT 1 slot, seq, node, ch, zone, vals
      FROM readings JOIN sel USING (node)
      WHERE stamp BETWEEN '2014-01-15' AND '2014-02-14'
      UNION ALL
      SELECT 2 slot, seq, node, ch, zone, vals
      FROM readings JOIN sel USING (node)
      WHERE stamp BETWEEN '2015-01-15' AND '2015-02-14'
    )
    SELECT slot, zone, tag, avg((v #>> '{}')::float8) mean, count(DISTINCT seq) n, count(DISTINCT node) inputs
    FROM win CROSS JOIN LATERAL jsonb_each(vals) m(k, v)
    LEFT JOIN labels d ON d.metric = k AND d.ch = win.ch
    GROUP BY 1, 2, 3$q$;
  j jsonb;
  p jsonb;
  dc jsonb;
  g jsonb;
  refs jsonb;
  m_oid oid := to_regclass('map_partial_win_reg.month_zone');
  mf bigint := 0;
  v_shape int;
BEGIN
  SET LOCAL sift.enable_agg=off;
  SET LOCAL sift.enable_scan=off;
  SET LOCAL sift.enable_col_scan=off;
  EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

  SET LOCAL sift.enable_agg=on;
  SET LOCAL sift.enable_scan=on;
  SET LOCAL sift.enable_col_scan=on;
  IF m_oid IS NOT NULL THEN
    mf := pg_stat_get_xact_blocks_fetched(m_oid);
  END IF;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE got AS ' || q INTO j;
  IF m_oid IS NOT NULL THEN
    mf := pg_stat_get_xact_blocks_fetched(m_oid) - mf;
  END IF;

  IF (SELECT count(DISTINCT slot) FROM wanted) <> 2 OR
     EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
    RAISE EXCEPTION 'Parity mismatch at %', p_stage;
  END IF;
  DROP TABLE wanted, got;

  p := j#>'{0,Plan}';
  dc := p#>'{Sift,Derived Coverage}';
  g := p#>'{Sift,Granules}';
  refs := coalesce(j#>'{0,Sift Refusals}', '[]'::jsonb);

  SELECT count(*) INTO v_shape
  FROM jsonb_array_elements(refs) r
  WHERE r->>'Slug' = 'derived_shape'
    AND r->>'Access Method' = 'sift_preagg'
    AND r->>'Candidate Index' = 'month_zone';

  INSERT INTO probe_res VALUES (
    p_stage,
    coalesce(dc->>'Planned Source', 'base'),
    coalesce(dc->>'Actual Source', 'base'),
    coalesce((g->>'Scanned')::int, 0),
    coalesce((g->>'Answered From Stored Aggregates')::int, 0),
    mf,
    v_shape
  );
END $$;

SELECT probe_stage('base');

CREATE INDEX month_zone ON readings USING sift_preagg(node, date_trunc('month', stamp::timestamp), ch, zone)
WITH (base='readings_col', unnest='vals.*',
      measures='avg(value), count(distinct seq), count(distinct node), per_fact',
      granularity='granule');
SELECT probe_stage('month_only');

CREATE INDEX daily_zone ON readings USING sift_preagg(node, stamp, ch, zone)
WITH (base='readings_col', unnest='vals.*',
      measures='avg(value), count(distinct seq), count(distinct node), per_fact',
      granularity='granule');
SELECT probe_stage('month_and_daily');

DROP INDEX month_zone;
SELECT probe_stage('daily_only');

DO $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  mo record;
  md record;
  do_rec record;
BEGIN
  IF (SELECT count(*) FROM probe_res) <> 4 THEN
    RAISE EXCEPTION 'Expected 4 probe rows, got %', (SELECT count(*) FROM probe_res);
  END IF;
  SELECT * INTO mo FROM probe_res WHERE stage = 'month_only';
  SELECT * INTO md FROM probe_res WHERE stage = 'month_and_daily';
  SELECT * INTO do_rec FROM probe_res WHERE stage = 'daily_only';

  IF mo.plan_src = 'month_zone' OR mo.actual_src <> 'base' OR mo.stored <> 0 OR mo.raw = 0 OR mo.month_fetches > 0 OR (pg18 AND mo.shape_refusals < 1) THEN
    RAISE EXCEPTION 'Unaligned month_zone must be refused without fetching blocks (plan=%, actual=%, stored=%, raw=%, fetches=%, shape=%)',
      mo.plan_src, mo.actual_src, mo.stored, mo.raw, mo.month_fetches, mo.shape_refusals;
  END IF;
  IF md.plan_src <> 'daily_zone' OR md.actual_src <> 'daily_zone' OR md.stored <> 6 OR md.raw <> 0 OR md.month_fetches > 0 OR (pg18 AND md.shape_refusals < 1) THEN
    RAISE EXCEPTION 'Partial window must plan and use daily_zone without fetching month_zone (plan=%, actual=%, stored=%, raw=%, fetches=%, shape=%)',
      md.plan_src, md.actual_src, md.stored, md.raw, md.month_fetches, md.shape_refusals;
  END IF;
  IF do_rec.plan_src <> 'daily_zone' OR do_rec.actual_src <> 'daily_zone' OR do_rec.stored <> 6 OR do_rec.raw <> 0 THEN
    RAISE EXCEPTION 'daily_only lost stored fast path (plan=%, actual=%, stored=%, raw=%)',
      do_rec.plan_src, do_rec.actual_src, do_rec.stored, do_rec.raw;
  END IF;
END $$;

SELECT stage, plan_src, actual_src, raw, stored, month_fetches,
       (current_setting('server_version_num')::int < 180000 OR
        shape_refusals = CASE WHEN stage IN ('month_only', 'month_and_daily') THEN 1 ELSE 0 END) AS shape_refusals_ok
FROM probe_res
ORDER BY CASE stage WHEN 'base' THEN 1 WHEN 'month_only' THEN 2 WHEN 'month_and_daily' THEN 3 ELSE 4 END;

DROP TABLE probe_res;
DROP SCHEMA map_partial_win_reg CASCADE;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
