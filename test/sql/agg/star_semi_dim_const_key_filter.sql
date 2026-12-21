-- Star semi-join constant key filter:
-- When a Sift Ordered Scan combines a constant IN / = ANY filter on the join key
-- with a large SEMI-join subquery, SiftStarDim must filter incoming semi-join keys
-- against the constant key set instead of loading every unfiltered key.
-- Includes NULL key cases in both the IN list and the semi-join input.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE mem1 (
  id int PRIMARY KEY,
  grp_owner int NOT NULL,
  k1 int,
  grp_id int,
  deleted_at timestamp
);
CREATE INDEX mem1_grp_owner_idx ON mem1 (grp_id, grp_owner) WHERE deleted_at IS NULL;
CREATE INDEX mem1_k1_owner_idx ON mem1 (k1, grp_owner) WHERE deleted_at IS NULL;

CREATE TABLE mem2 (
  id int PRIMARY KEY,
  grp_id int NOT NULL,
  k1 int NOT NULL,
  deleted_at timestamp
);
CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (grp_id, k1) WHERE deleted_at IS NULL;

CREATE TABLE facts (
  id int PRIMARY KEY,
  k1 int,
  tag int NOT NULL,
  ts date NOT NULL,
  updated_at timestamp NOT NULL,
  deleted_at timestamp
);
CREATE INDEX facts_k1_idx ON facts (k1);

-- Owner 100 owns 50 groups x 1,000 k1 values = 50,000 k1 keys via mem1 JOIN mem2
INSERT INTO mem1
SELECT g, 100, NULL, g, NULL::timestamp FROM generate_series(1, 50) g;

-- Extra member row with NULL k1
INSERT INTO mem1 VALUES (999999, 100, NULL, NULL, NULL);

INSERT INTO mem2
SELECT g, 1 + ((g - 1) / 1000), g, NULL::timestamp FROM generate_series(1, 50000) g;

-- 20,000 facts across k1 1..1000, plus a few NULL k1 rows
INSERT INTO facts
SELECT g,
       CASE WHEN g % 5000 = 0 THEN NULL ELSE 1 + (g % 1000) END,
       g % 7,
       date '2026-07-01' + (g % 60),
       timestamp '2026-07-01 00:00:00' + ((g % 500000) || ' seconds')::interval,
       NULL::timestamp
FROM generate_series(1, 20000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, k1, tag, ts, updated_at, deleted_at)
  WITH (key_order = 'k1, ts');

VACUUM ANALYZE mem1, mem2, facts;

-- Verify Lookup Rows Loaded <= 10 (constant IN list size) under SIFT
SELECT current_setting('server_version_num')::int >= 180000 AS is_pg18 \gset
\if :is_pg18
DO $$
DECLARE
  p jsonb;
  scan_node jsonb;
  rows_loaded int;
  q text := $q$
    SELECT f.id
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
      AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31'
      AND f.updated_at >= '2026-07-01'
      AND f.k1 IN (
        SELECT m1.k1 FROM mem1 m1
        WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100) AND m1.k1 IS NOT NULL
        UNION
        SELECT m2.k1 FROM mem1 m1
        JOIN mem2 m2 ON m2.grp_id = m1.grp_id AND m2.deleted_at IS NULL
        WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100)
      )
    ORDER BY f.updated_at DESC NULLS LAST, f.id
    LIMIT 100 OFFSET 0
  $q$;
BEGIN
  EXECUTE 'SET LOCAL enable_indexscan = off';
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, SIFT) ' || q INTO p;

  scan_node := p->0->'Plan'->'Plans'->0;
  IF scan_node->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Ordered Scan' THEN
    RAISE EXCEPTION 'expected Sift Ordered Scan, got %', scan_node->>'Node Type';
  END IF;

  rows_loaded := COALESCE((scan_node->'Plans'->0->>'Actual Rows')::numeric::int, 0);
  IF rows_loaded > 10 THEN
    RAISE EXCEPTION 'SiftStarDim received % unfiltered semi-join keys (expected <= 10)', rows_loaded;
  END IF;
  RAISE NOTICE 'semi_dim_const_filter_ok: rows_loaded <= 10';
END $$;
\endif

-- Parity check: NULL in IN list and NULL in semi-join member table
BEGIN;
SET LOCAL enable_indexscan = off;
CREATE TEMP TABLE res_sift AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, NULL)
  AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31'
  AND f.updated_at >= '2026-07-01'
  AND f.k1 IN (
    SELECT m1.k1 FROM mem1 m1
    WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100)
    UNION
    SELECT m2.k1 FROM mem1 m1
    JOIN mem2 m2 ON m2.grp_id = m1.grp_id AND m2.deleted_at IS NULL
    WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100)
  )
ORDER BY f.updated_at DESC NULLS LAST, f.id
LIMIT 100 OFFSET 0;

SET LOCAL sift.enable_agg = off;
CREATE TEMP TABLE res_pg AS
SELECT f.id
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.k1 IN (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, NULL)
  AND f.ts >= '2026-07-01' AND f.ts <= '2026-08-31'
  AND f.updated_at >= '2026-07-01'
  AND f.k1 IN (
    SELECT m1.k1 FROM mem1 m1
    WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100)
    UNION
    SELECT m2.k1 FROM mem1 m1
    JOIN mem2 m2 ON m2.grp_id = m1.grp_id AND m2.deleted_at IS NULL
    WHERE m1.deleted_at IS NULL AND m1.grp_owner IN (100)
  )
ORDER BY f.updated_at DESC NULLS LAST, f.id
LIMIT 100 OFFSET 0;

SELECT (SELECT count(*) FROM res_sift) = (SELECT count(*) FROM res_pg) AS count_match,
       (SELECT count(*) FROM (SELECT id FROM res_sift EXCEPT ALL SELECT id FROM res_pg) d) = 0 AS sift_minus_pg_empty,
       (SELECT count(*) FROM (SELECT id FROM res_pg EXCEPT ALL SELECT id FROM res_sift) d) = 0 AS pg_minus_sift_empty;
ROLLBACK;

DROP TABLE facts, mem2, mem1;
DROP EXTENSION pg_sift;
