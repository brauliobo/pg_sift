-- Covering sibling sift_preagg rollup for sift_scope build, wide-scope refresh,
-- and incremental dirty-part refresh (plus partial-preagg rejection and top-k parity).
SET client_min_messages = warning;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE SCHEMA scope_sibling_preagg_rollup;
SET search_path = scope_sibling_preagg_rollup, public;

CREATE TABLE mem1 (
  scope_id int NOT NULL,
  ent_id   int NOT NULL,
  PRIMARY KEY (scope_id, ent_id)
);

INSERT INTO mem1
SELECT (e - 1) / 5 + 1, e
FROM generate_series(1, 20) e;

CREATE TABLE facts (
  id     bigserial PRIMARY KEY,
  ent_id int NOT NULL,
  dt     date NOT NULL,
  c1     int NOT NULL,
  v1     int NOT NULL,
  v2     double precision NOT NULL
);

-- 80,000 rows over 20 entities x 10 days x 4 c1 values = 800 preagg cells.
INSERT INTO facts (ent_id, dt, c1, v1, v2)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-01-01' + ((g - 1) % 10),
  ((g - 1) % 4) + 1,
  (((g::bigint * 1103515245 + 12345) % 100000))::int,
  (((g::bigint * 1664525 + 1013904223) % 100000)) / 100.0
FROM generate_series(1, 80000) g; -- multi-granule parts to exercise sibling preagg whole-part rollup

CREATE INDEX facts_col_idx ON facts USING sift_col (ent_id, dt, c1, v1, v2);
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_col_idx');

-- A partial sift_preagg must not be chosen as covering for an unfiltered sift_scope.
CREATE INDEX facts_preagg_partial ON facts USING sift_preagg (ent_id, dt, c1)
  WITH (base = 'facts_col_idx', measures = 'count(*), sum(v1), sum(v2)', granularity = 'part')
  WHERE c1 = 1;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_preagg_partial');

-- Unfiltered covering sibling sift_preagg on the same base sift_col.
CREATE INDEX facts_preagg_a ON facts USING sift_preagg (ent_id, dt, c1)
  WITH (base = 'facts_col_idx', measures = 'count(*), sum(v1), sum(v2)', granularity = 'part');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_preagg_a');

CREATE TEMP TABLE io_snap (
  phase text NOT NULL,
  idx   text NOT NULL,
  blks  bigint NOT NULL,
  PRIMARY KEY (phase, idx)
);

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, dt)
  WITH (base = 'facts_col_idx', pairs = 'scope_sibling_preagg_rollup.mem1(ent_id, scope_id)', dims = 'c1', measures = 'v1, v2');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'build_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

-- Wide-scope refresh covering all 20 entities.
INSERT INTO mem1
SELECT 99, e FROM generate_series(1, 20) e;

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'wide_before', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_scope_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'wide_after', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

-- Incremental dirty-part refresh: ingest 40,000 rows, settle base, refresh preagg, then scope.
INSERT INTO facts (ent_id, dt, c1, v1, v2)
SELECT
  ((g - 1) % 20) + 1,
  DATE '2025-02-01' + ((g - 1) % 10),
  ((g - 1) % 4) + 1,
  (((g::bigint * 1103515245 + 54321) % 100000))::int,
  (((g::bigint * 1664525 + 987654321) % 100000)) / 100.0
FROM generate_series(1, 40000) g;

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_col_idx');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'inc_before_preagg', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_preagg_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'inc_after_preagg', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

SELECT count(*) >= 0 AS maintained FROM sift.maintain('scope_sibling_preagg_rollup.facts_scope_a');

SELECT pg_stat_force_next_flush();
INSERT INTO io_snap
SELECT 'inc_after_scope', indexrelname, idx_blks_hit + idx_blks_read
FROM pg_statio_user_indexes
WHERE schemaname = 'scope_sibling_preagg_rollup'
  AND indexrelname IN ('facts_col_idx', 'facts_preagg_a', 'facts_preagg_partial');

-- Structural integrity check on all indexes.
SELECT count(*) AS check_problems
FROM (
  SELECT * FROM sift.check('scope_sibling_preagg_rollup.facts_col_idx', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_rollup.facts_preagg_a', true)
  UNION ALL
  SELECT * FROM sift.check('scope_sibling_preagg_rollup.facts_scope_a', true)
) t;

-- Bidirectional EXCEPT ALL parity on grouped aggregates and top-k ordered scan.
CREATE TEMP TABLE agg_on AS
SELECT date_trunc('month', f.dt)::date AS m, f.c1, count(*) AS cnt, sum(f.v1) AS s1, round(sum(f.v2)::numeric, 2) AS s2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99
GROUP BY 1, 2;

CREATE TEMP TABLE topk_on AS
SELECT f.id, f.ent_id, f.dt, f.c1
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99
ORDER BY f.dt DESC, f.id DESC
LIMIT 10;

SET sift.enable_agg = off;
CREATE TEMP TABLE agg_off AS
SELECT date_trunc('month', f.dt)::date AS m, f.c1, count(*) AS cnt, sum(f.v1) AS s1, round(sum(f.v2)::numeric, 2) AS s2
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99
GROUP BY 1, 2;

CREATE TEMP TABLE topk_off AS
SELECT f.id, f.ent_id, f.dt, f.c1
FROM facts f
JOIN mem1 m ON m.ent_id = f.ent_id
WHERE m.scope_id = 99
ORDER BY f.dt DESC, f.id DESC
LIMIT 10;
RESET sift.enable_agg;

SELECT
  (SELECT count(*) FROM (SELECT * FROM agg_on EXCEPT ALL SELECT * FROM agg_off) t) AS agg_on_minus_off,
  (SELECT count(*) FROM (SELECT * FROM agg_off EXCEPT ALL SELECT * FROM agg_on) t) AS agg_off_minus_on,
  (SELECT count(*) FROM (SELECT * FROM topk_on EXCEPT ALL SELECT * FROM topk_off) t) AS topk_on_minus_off,
  (SELECT count(*) FROM (SELECT * FROM topk_off EXCEPT ALL SELECT * FROM topk_on) t) AS topk_off_minus_on;

-- Verify I/O counters: build, wide-scope refresh, and incremental refresh all consume facts_preagg_a
-- and avoid reading raw base sift_col payload blocks or the partial preagg.
WITH deltas AS (
  SELECT
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'facts_col_idx') AS build_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'facts_preagg_a') AS build_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'build_before' AND b.idx = a.idx WHERE a.phase = 'build_after' AND a.idx = 'facts_preagg_partial') AS build_partial,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'wide_before' AND b.idx = a.idx WHERE a.phase = 'wide_after' AND a.idx = 'facts_col_idx') AS wide_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'wide_before' AND b.idx = a.idx WHERE a.phase = 'wide_after' AND a.idx = 'facts_preagg_a') AS wide_pa,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'inc_before_preagg' AND b.idx = a.idx WHERE a.phase = 'inc_after_preagg' AND a.idx = 'facts_col_idx') AS inc_pa_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'inc_after_preagg' AND b.idx = a.idx WHERE a.phase = 'inc_after_scope' AND a.idx = 'facts_col_idx') AS inc_sc_col,
    (SELECT a.blks - b.blks FROM io_snap a JOIN io_snap b ON b.phase = 'inc_after_preagg' AND b.idx = a.idx WHERE a.phase = 'inc_after_scope' AND a.idx = 'facts_preagg_a') AS inc_sc_pa
)
SELECT
  build_pa > 0 AND build_col <= 20 AS build_rollup_ok,
  build_partial = 0 AS partial_ignored_ok,
  wide_pa > 0 AND wide_col <= 20 AS wide_rollup_ok,
  inc_sc_pa > 0 AND inc_sc_col < inc_pa_col AS inc_rollup_ok
FROM deltas;

DROP SCHEMA scope_sibling_preagg_rollup CASCADE;
DROP EXTENSION pg_sift;
