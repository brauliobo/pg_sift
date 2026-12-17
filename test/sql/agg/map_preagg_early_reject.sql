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

CREATE SCHEMA map_early_reject_reg;
SET search_path=map_early_reject_reg, public;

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
  region text,
  tier int,
  vals jsonb
);
INSERT INTO readings
SELECT i,
  i / 1024,
  DATE '2014-01-01' + ((i / 8) % 64) + 365 * ((i / 512) % 2),
  (i / 8) % 2,
  (i / 8) % 3,
  'r' || (i % 4),
  7,
  jsonb_build_object('alpha', i % 11, 'beta', i % 8, 'gamma', (i + 8) % 11)
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) nodes, labels, readings;

CREATE INDEX readings_col ON readings USING sift_col(seq, node, stamp, ch, zone, region, tier, vals)
WITH (key_order='node,stamp', paths='vals.* float8', buckets='vals.*: [6.0, 8.0]', preagg='off');

CREATE TEMP TABLE probe_res(
  stage text,
  axis text,
  plan_src text,
  actual_src text,
  raw int,
  stored int,
  touches int,
  misleading int,
  winner_msg int,
  shape_refusals int,
  dim_cov_distinguished int,
  PRIMARY KEY (stage, axis)
);

CREATE FUNCTION probe_stage(p_stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  t record;
  q text;
  j jsonb;
  p jsonb;
  dc jsonb;
  g jsonb;
  refs jsonb;
  v_misleading int;
  v_winner_msg int;
  v_shape int;
  v_cov_dist int;
BEGIN
  FOR t IN SELECT * FROM (VALUES
    ('aligned',  'zone',   DATE '2014-01-01', DATE '2014-01-31'),
    ('partial',  'zone',   DATE '2014-01-15', DATE '2014-02-14'),
    ('total',    NULL,     DATE '2014-01-15', DATE '2014-02-14'),
    ('constant', 'tier',   DATE '2014-01-15', DATE '2014-02-14'),
    ('missing',  'region', DATE '2014-01-15', DATE '2014-02-14')
  ) x(axis, dim, lo, hi) LOOP
    q := format($q$WITH sel AS MATERIALIZED (SELECT * FROM nodes),
      win AS NOT MATERIALIZED (
        SELECT 1 slot, seq, node, ch, zone, region, tier, vals
        FROM readings JOIN sel USING (node) WHERE stamp BETWEEN %1$L AND %2$L
        UNION ALL
        SELECT 2 slot, seq, node, ch, zone, region, tier, vals
        FROM readings JOIN sel USING (node) WHERE stamp BETWEEN %3$L AND %4$L)
      SELECT slot, %5$stag, avg((v #>> '{}')::float8) mean, count(DISTINCT seq) n, count(DISTINCT node) inputs
      FROM win CROSS JOIN LATERAL jsonb_each(vals) m(k, v)
      LEFT JOIN labels d ON d.metric = k AND d.ch = win.ch
      GROUP BY 1, 2%6$s$q$,
      t.lo, t.hi, t.lo + 365, t.hi + 365,
      coalesce(t.dim || ', ', ''),
      CASE WHEN t.dim IS NULL THEN '' ELSE ', 3' END);

    SET LOCAL sift.enable_agg=off;
    SET LOCAL sift.enable_scan=off;
    SET LOCAL sift.enable_col_scan=off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg=on;
    SET LOCAL sift.enable_scan=on;
    SET LOCAL sift.enable_col_scan=on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
      CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
      ') CREATE TEMP TABLE got AS ' || q INTO j;

    IF (SELECT count(DISTINCT slot) FROM wanted) <> 2 OR
       EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
      RAISE EXCEPTION 'Parity mismatch %/%', p_stage, t.axis;
    END IF;
    DROP TABLE wanted, got;

    p := j#>'{0,Plan}';
    dc := p#>'{Sift,Derived Coverage}';
    g := p#>'{Sift,Granules}';
    refs := coalesce(j#>'{0,Sift Refusals}', '[]'::jsonb);

    SELECT count(*) INTO v_misleading
    FROM jsonb_array_elements(refs) r
    WHERE r->>'Slug' = 'cost'
      AND r->>'Reason' LIKE '%normal plan is estimated cheaper%'
      AND (r->>'Scan Cost')::numeric * 1.01 < (r->>'Normal Cost')::numeric;

    SELECT count(*) INTO v_winner_msg
    FROM jsonb_array_elements(refs) r
    WHERE r->>'Slug' = 'cost'
      AND r->>'Reason' LIKE 'another summary candidate was selected%';

    SELECT count(*) INTO v_shape
    FROM jsonb_array_elements(refs) r
    WHERE r->>'Slug' = 'derived_shape'
      AND r->>'Access Method' = 'sift_preagg';

    SELECT count(*) INTO v_cov_dist
    FROM jsonb_array_elements(refs) r
    WHERE r->>'Candidate Index' = 'daily'
      AND (r->>'Linked Row Ratio')::numeric = 100.0
      AND (r->>'Coverage')::numeric < (r->>'Linked Row Ratio')::numeric;

    INSERT INTO probe_res VALUES (
      p_stage, t.axis,
      coalesce(dc->>'Planned Source', 'base'),
      coalesce(dc->>'Actual Source', 'base'),
      coalesce((g->>'Scanned')::int, 0),
      coalesce((g->>'Answered From Stored Aggregates')::int, 0),
      coalesce((p->>'Shared Hit Blocks')::int, 0) +
      coalesce((p->>'Local Hit Blocks')::int, 0) +
      coalesce((p->>'Shared Read Blocks')::int, 0) +
      coalesce((p->>'Local Read Blocks')::int, 0),
      v_misleading, v_winner_msg, v_shape, v_cov_dist
    );
  END LOOP;
END $$;

SELECT probe_stage('base');

CREATE INDEX month_zone ON readings USING sift_preagg(node, date_trunc('month', stamp::timestamp), ch, zone)
WITH (base='readings_col', unnest='vals.*',
      measures='avg(value), count(distinct seq), count(distinct node), per_fact',
      granularity='granule');
CREATE INDEX daily ON readings USING sift_preagg(node, stamp, ch)
WITH (base='readings_col', unnest='vals.*',
      measures='avg(value), count(distinct seq), count(distinct node), per_fact',
      granularity='granule');

SELECT probe_stage('mixed');

CREATE INDEX daily_zone ON readings USING sift_preagg(node, stamp, ch, zone)
WITH (base='readings_col', unnest='vals.*',
      measures='avg(value), count(distinct seq), count(distinct node), per_fact',
      granularity='granule');

SELECT probe_stage('covered');

DO $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  bad text;
BEGIN
  IF (SELECT count(*) FROM probe_res) <> 15 THEN
    RAISE EXCEPTION 'Expected 15 probe rows, got %', (SELECT count(*) FROM probe_res);
  END IF;
  IF EXISTS (SELECT FROM probe_res WHERE misleading > 0) THEN
    RAISE EXCEPTION 'Found misleading normal-plan cost refusal on cheaper summary candidate';
  END IF;
  SELECT string_agg(c.stage || '(' || c.plan_src || ',' || c.touches || '>' || (b.touches + 20) || ')', ', ')
  INTO bad
  FROM probe_res c JOIN probe_res b USING (axis)
  WHERE b.stage = 'base' AND c.stage IN ('mixed', 'covered') AND c.axis = 'missing'
    AND (c.plan_src <> 'base' OR c.actual_src <> 'base' OR c.stored <> 0 OR c.raw = 0 OR c.touches > b.touches + 20);
  IF bad IS NOT NULL THEN
    RAISE EXCEPTION 'Missing text dim was not rejected before opening summary candidates: %', bad;
  END IF;
  IF EXISTS (
    SELECT FROM probe_res
    WHERE (stage IN ('mixed', 'covered') AND axis IN ('aligned', 'total', 'constant') AND (stored = 0 OR raw <> 0))
       OR (stage = 'covered' AND axis = 'partial' AND (stored = 0 OR raw <> 0))
       OR (stage = 'mixed' AND axis = 'partial' AND (stored <> 0 OR raw = 0))
  ) THEN
    RAISE EXCEPTION 'Lost stored fast path or constant-zone retention';
  END IF;
  IF pg18 AND NOT EXISTS (
    SELECT FROM probe_res
    WHERE stage = 'covered' AND axis = 'aligned' AND winner_msg = 2 AND dim_cov_distinguished = 1
  ) THEN
    RAISE EXCEPTION 'Expected winner-selected cost refusal and linked vs dim coverage distinction';
  END IF;
  IF pg18 AND NOT EXISTS (
    SELECT FROM probe_res
    WHERE stage = 'covered' AND axis = 'missing' AND shape_refusals = 3
  ) THEN
    RAISE EXCEPTION 'Expected all 3 summaries refused with derived_shape for missing text dim';
  END IF;
END $$;

SELECT stage, axis, plan_src, actual_src,
       raw > 0 AS scanned_raw,
       stored > 0 AS used_stored,
       misleading,
       (current_setting('server_version_num')::int < 180000 OR
        (winner_msg = CASE WHEN stage = 'mixed' AND axis = 'aligned' THEN 1
                           WHEN stage = 'covered' AND axis = 'aligned' THEN 2
                           WHEN stage = 'covered' AND axis IN ('partial', 'total', 'constant') THEN 1
                           ELSE 0 END
         AND shape_refusals = CASE WHEN stage = 'mixed' AND axis IN ('partial', 'total', 'constant') THEN 1
                                   WHEN stage = 'mixed' AND axis = 'missing' THEN 2
                                   WHEN stage = 'covered' AND axis IN ('partial', 'total', 'constant') THEN 1
                                   WHEN stage = 'covered' AND axis = 'missing' THEN 3
                                   ELSE 0 END
         AND dim_cov_distinguished = CASE WHEN (stage = 'mixed' AND axis = 'aligned')
                                            OR (stage = 'covered' AND axis IN ('aligned', 'partial')) THEN 1
                                          ELSE 0 END)) AS refusals_ok
FROM probe_res
ORDER BY CASE stage WHEN 'base' THEN 1 WHEN 'mixed' THEN 2 ELSE 3 END,
         CASE axis WHEN 'aligned' THEN 1 WHEN 'partial' THEN 2 WHEN 'total' THEN 3 WHEN 'constant' THEN 4 ELSE 5 END;

DROP TABLE probe_res;
DROP SCHEMA map_early_reject_reg CASCADE;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
