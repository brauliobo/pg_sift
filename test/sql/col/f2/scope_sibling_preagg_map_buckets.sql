-- Covering sibling unnest sift_preagg rollup for sift_scope with map measures,
-- bucket counts, per_fact, partial predicate, text dims, and per-part cost gate.
SET client_min_messages = warning;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE SCHEMA scope_sibling_preagg_map_buckets;
SET search_path = scope_sibling_preagg_map_buckets, public;

CREATE TABLE mem1 (
  scope_id int NOT NULL,
  ent_id   int NOT NULL,
  PRIMARY KEY (scope_id, ent_id)
);

-- Overlapping scopes (non-clustered) so SIFT_SMETA_CLUSTERED is not auto-selected.
INSERT INTO mem1
SELECT (e - 1) / 5 + 1, e
FROM generate_series(1, 20) e;
INSERT INTO mem1
SELECT 10, e
FROM generate_series(1, 20) e;

CREATE TABLE facts (
  id     bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  dt     date NOT NULL,
  k2     int NOT NULL,
  t1     text NOT NULL,
  t2     text NOT NULL,
  doc    jsonb NOT NULL,
  flag   int
);

INSERT INTO facts (ent_id, dt, k2, t1, t2, doc, flag)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-01-01' + ((g - 1) % 10),
  ((g - 1) % 4) + 1,
  'a' || (((g - 1) % 4) + 1)::text,
  'b' || (((g - 1) % 2) + 1)::text,
  jsonb_build_object(
    'm', jsonb_build_object(
      'x1', round((4.0 + ((abs(hashtext(g::text)) % 6000) / 1000.0))::numeric, 3),
      'x2', round((4.0 + ((abs(hashtext((g + 900000)::text)) % 6000) / 1000.0))::numeric, 3)
    )
  ),
  CASE WHEN g % 10 = 0 THEN 1 ELSE NULL END
FROM generate_series(1, 50000) g;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, k2, t1, t2, doc, flag)
  WITH (key_order = 'ent_id, dt', paths = 'doc.m.* float8');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.col_idx');

CREATE TEMP TABLE io_snap (
  phase text NOT NULL,
  idx   text NOT NULL,
  blks  bigint NOT NULL,
  PRIMARY KEY (phase, idx)
);

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'pa_build_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname = 'col_idx';

CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, dt, k2, t1, t2)
  WITH (
    base = 'col_idx',
    unnest = 'doc.m.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = 'granule'
  )
  WHERE (flag IS NULL);
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'pa_build_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('col_idx', 'preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('col_idx', 'preagg_a');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
  WITH (
    base = 'col_idx',
    pairs = 'scope_sibling_preagg_map_buckets.mem1(ent_id, scope_id)',
    dims = 'k2, t1, t2',
    measures = 'k2, doc.m.*: [6.0, 8.0]'
  )
  WHERE (flag IS NULL);

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('col_idx', 'preagg_a');

-- Insert 1 new part's worth of rows + add a wide scope covering all 20 entities.
INSERT INTO facts (ent_id, dt, k2, t1, t2, doc, flag)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-01-11' + ((g - 1) % 5),
  ((g - 1) % 4) + 1,
  'a' || (((g - 1) % 4) + 1)::text,
  'b' || (((g - 1) % 2) + 1)::text,
  jsonb_build_object(
    'm', jsonb_build_object(
      'x1', round((4.0 + ((abs(hashtext((g + 200000)::text)) % 6000) / 1000.0))::numeric, 3),
      'x2', round((4.0 + ((abs(hashtext((g + 700000)::text)) % 6000) / 1000.0))::numeric, 3)
    )
  ),
  CASE WHEN g % 10 = 0 THEN 1 ELSE NULL END
FROM generate_series(1, 10000) g;

INSERT INTO mem1
SELECT 99, e FROM generate_series(1, 20) e;

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.col_idx');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'refresh_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('col_idx', 'preagg_a');

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.scope_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'refresh_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('col_idx', 'preagg_a');

-- High-cardinality control: near-1:1 preagg larger than base sift_col must be skipped.
CREATE TABLE f_high (
  id     bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  dt     date NOT NULL,
  k2     int NOT NULL,
  val    int NOT NULL
);

INSERT INTO f_high (ent_id, dt, k2, val)
SELECT
  (c % 20) + 1,
  DATE '2025-01-01' + ((c / 20) % 400),
  (c / 8000) + 1,
  (abs(hashtext(g::text)) % 1000000000)
FROM generate_series(1, 36000) g
CROSS JOIN LATERAL (SELECT (g - 1) % 32000 AS c) s;

CREATE INDEX f_high_col ON f_high USING sift_col (ent_id, dt, k2, val);
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.f_high_col');

CREATE INDEX f_high_preagg ON f_high USING sift_preagg (ent_id, dt, k2)
  WITH (base = 'f_high_col', granularity = 'part', measures = 'count(*), sum(val)');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_map_buckets.f_high_preagg');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'hi_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('f_high_col', 'f_high_preagg');

CREATE INDEX scope_hi ON f_high USING sift_scope (ent_id, dt)
  WITH (base = 'f_high_col', pairs = 'scope_sibling_preagg_map_buckets.mem1(ent_id, scope_id)', dims = 'k2', measures = 'val');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'hi_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_map_buckets' AND indexrelname IN ('f_high_col', 'f_high_preagg');

-- Structural integrity check on all indexes.
SELECT count(*) AS check_problems
FROM (
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.col_idx', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.preagg_a', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.scope_a', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.f_high_col', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.f_high_preagg', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_map_buckets.scope_hi', true)
) t;

-- Bidirectional EXCEPT ALL parity on scalar k2 + map avg + buckets.
CREATE TEMP TABLE scalar_on AS
SELECT date_trunc('month', f.dt)::date AS mo, f.t1, f.t2, count(*) AS cnt, sum(f.k2) AS s_k2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1, 2, 3;

CREATE TEMP TABLE map_on AS
SELECT
  kv.key AS k,
  count(*) AS cnt,
  round(avg((kv.value)::float8)::numeric, 4) AS avg_v,
  count(*) FILTER (WHERE (kv.value)::float8 < 6.0) AS b0,
  count(*) FILTER (WHERE (kv.value)::float8 >= 6.0 AND (kv.value)::float8 < 8.0) AS b1,
  count(*) FILTER (WHERE (kv.value)::float8 >= 8.0) AS b2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
CROSS JOIN LATERAL jsonb_each_text(f.doc -> 'm') kv(key, value)
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1;

SET sift.enable_agg = off;
CREATE TEMP TABLE scalar_off AS
SELECT date_trunc('month', f.dt)::date AS mo, f.t1, f.t2, count(*) AS cnt, sum(f.k2) AS s_k2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1, 2, 3;

CREATE TEMP TABLE map_off AS
SELECT
  kv.key AS k,
  count(*) AS cnt,
  round(avg((kv.value)::float8)::numeric, 4) AS avg_v,
  count(*) FILTER (WHERE (kv.value)::float8 < 6.0) AS b0,
  count(*) FILTER (WHERE (kv.value)::float8 >= 6.0 AND (kv.value)::float8 < 8.0) AS b1,
  count(*) FILTER (WHERE (kv.value)::float8 >= 8.0) AS b2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
CROSS JOIN LATERAL jsonb_each_text(f.doc -> 'm') kv(key, value)
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1;
RESET sift.enable_agg;

SELECT
  (SELECT count(*) FROM (SELECT * FROM scalar_on EXCEPT ALL SELECT * FROM scalar_off) t) AS scalar_on_minus_off,
  (SELECT count(*) FROM (SELECT * FROM scalar_off EXCEPT ALL SELECT * FROM scalar_on) t) AS scalar_off_minus_on,
  (SELECT count(*) FROM (SELECT * FROM map_on EXCEPT ALL SELECT * FROM map_off) t) AS map_on_minus_off,
  (SELECT count(*) FROM (SELECT * FROM map_off EXCEPT ALL SELECT * FROM map_on) t) AS map_off_minus_on;

WITH deltas AS (
  SELECT
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'pa_build_before' AND b.idx = a.idx WHERE a.phase = 'pa_build_after' AND a.idx = 'col_idx') AS raw_base_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'col_idx') AS build_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'preagg_a') AS build_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'refresh_before' AND b.idx = a.idx WHERE a.phase = 'refresh_after' AND a.idx = 'col_idx') AS refresh_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'refresh_before' AND b.idx = a.idx WHERE a.phase = 'refresh_after' AND a.idx = 'preagg_a') AS refresh_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'hi_before' AND b.idx = a.idx WHERE a.phase = 'hi_after' AND a.idx = 'f_high_preagg') AS hi_pa
)
SELECT
  build_pa > 0 AND build_col * 2 < raw_base_col AS build_rollup_ok,
  refresh_pa > 0 AND refresh_col * 2 < raw_base_col AS refresh_rollup_ok,
  hi_pa = 0 AS high_card_skipped_ok
FROM deltas;

DROP SCHEMA scope_sibling_preagg_map_buckets CASCADE;
DROP EXTENSION pg_sift;
