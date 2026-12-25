-- Covering sibling sift_preagg rollup for sift_scope with matching partial predicate
-- (WHERE flag IS NULL), text dictionary dims (t1, t2), and granularity = 'granule',
-- plus mismatched partial-preagg rejection and parity checks.
SET client_min_messages = warning;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE SCHEMA scope_sibling_preagg_granule_text;
SET search_path = scope_sibling_preagg_granule_text, public;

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
  val    int NOT NULL,
  flag   int
);

-- 120,000 rows over 20 entities x 10 days x 4 k2 x 4 t1 x 2 t2 (~10% flagged out).
INSERT INTO facts (ent_id, dt, k2, t1, t2, val, flag)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-01-01' + ((g - 1) % 10),
  ((g - 1) % 4) + 1,
  'a' || (((g - 1) % 4) + 1)::text,
  'b' || (((g - 1) % 2) + 1)::text,
  hashtext(g::text),
  CASE WHEN g % 10 = 0 THEN 1 ELSE NULL END
FROM generate_series(1, 120000) g; -- multi-part base so sibling preagg block-read savings are measurable

CREATE INDEX col_idx ON facts USING sift_col (ent_id, dt, k2, t1, t2, val, flag)
  WITH (key_order = 'ent_id, dt');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.col_idx');

-- A stricter partial preagg must not be chosen for WHERE (flag IS NULL).
CREATE INDEX preagg_narrow ON facts USING sift_preagg (ent_id, dt, k2, t1, t2)
  WITH (base = 'col_idx', granularity = 'granule', measures = 'count(*), sum(val)')
  WHERE (flag IS NULL AND k2 = 1);
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.preagg_narrow');

CREATE TEMP TABLE io_snap (
  phase text NOT NULL,
  idx   text NOT NULL,
  blks  bigint NOT NULL,
  PRIMARY KEY (phase, idx)
);

-- Measure raw base col_idx block reads during sibling preagg_a build as a baseline.
SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'pa_build_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname = 'col_idx';

CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, dt, k2, t1, t2)
  WITH (base = 'col_idx', granularity = 'granule', measures = 'count(*), sum(val)')
  WHERE (flag IS NULL);
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'pa_build_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname IN ('col_idx', 'preagg_a', 'preagg_narrow');

-- Build sift_scope over the same base col_idx with matching WHERE (flag IS NULL).
SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname IN ('col_idx', 'preagg_a', 'preagg_narrow');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
  WITH (base = 'col_idx', pairs = 'scope_sibling_preagg_granule_text.mem1(ent_id, scope_id)', dims = 'k2, t1, t2', measures = 'val')
  WHERE (flag IS NULL);

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname IN ('col_idx', 'preagg_a', 'preagg_narrow');

-- Insert 1 new part's worth of rows + add a wide scope covering all 20 entities.
INSERT INTO facts (ent_id, dt, k2, t1, t2, val, flag)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-01-11' + ((g - 1) % 5),
  ((g - 1) % 4) + 1,
  'a' || (((g - 1) % 4) + 1)::text,
  'b' || (((g - 1) % 2) + 1)::text,
  hashtext((g + 500000)::text),
  CASE WHEN g % 10 = 0 THEN 1 ELSE NULL END
FROM generate_series(1, 20000) g;

INSERT INTO mem1
SELECT 99, e FROM generate_series(1, 20) e;

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.col_idx');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'refresh_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname IN ('col_idx', 'preagg_a', 'preagg_narrow');

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_granule_text.scope_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'refresh_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_granule_text' AND indexrelname IN ('col_idx', 'preagg_a', 'preagg_narrow');

-- Structural integrity check on all indexes.
SELECT count(*) AS check_problems
FROM (
  SELECT * FROM sift.check('scope_sibling_preagg_granule_text.col_idx', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_granule_text.preagg_a', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_granule_text.scope_a', true)
) t;

-- Bidirectional EXCEPT ALL parity against sift.enable_agg = off.
CREATE TEMP TABLE res_on AS
SELECT date_trunc('month', f.dt)::date AS mo, f.k2, f.t1, f.t2, count(*) AS cnt, sum(f.val) AS s_val
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1, 2, 3, 4;

SET sift.enable_agg = off;
CREATE TEMP TABLE res_off AS
SELECT date_trunc('month', f.dt)::date AS mo, f.k2, f.t1, f.t2, count(*) AS cnt, sum(f.val) AS s_val
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99 AND f.flag IS NULL
GROUP BY 1, 2, 3, 4;
RESET sift.enable_agg;

SELECT
  (SELECT count(*) FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t) AS on_minus_off,
  (SELECT count(*) FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t) AS off_minus_on;

WITH deltas AS (
  SELECT
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'pa_build_before' AND b.idx = a.idx WHERE a.phase = 'pa_build_after' AND a.idx = 'col_idx') AS raw_base_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'col_idx') AS build_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'preagg_a') AS build_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'preagg_narrow') AS build_narrow,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'refresh_before' AND b.idx = a.idx WHERE a.phase = 'refresh_after' AND a.idx = 'col_idx') AS refresh_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'refresh_before' AND b.idx = a.idx WHERE a.phase = 'refresh_after' AND a.idx = 'preagg_a') AS refresh_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'refresh_before' AND b.idx = a.idx WHERE a.phase = 'refresh_after' AND a.idx = 'preagg_narrow') AS refresh_narrow
)
SELECT
  build_pa > 0 AND build_col * 2 < raw_base_col AS build_rollup_ok,
  build_narrow = 0 AS narrow_ignored_ok,
  refresh_pa > 0 AND refresh_col * 2 < raw_base_col AS refresh_rollup_ok
FROM deltas;

DROP SCHEMA scope_sibling_preagg_granule_text CASCADE;
DROP EXTENSION pg_sift;
