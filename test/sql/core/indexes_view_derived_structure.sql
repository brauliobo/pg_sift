\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

CREATE TABLE facts (
  id bigserial NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

CREATE TABLE mem1 (
  entity_id int NOT NULL,
  scope_a int NOT NULL
);
CREATE INDEX mem1_pairs ON mem1 (entity_id, scope_a);

INSERT INTO mem1 SELECT g, (g % 5) + 1 FROM generate_series(1, 50) g;

INSERT INTO facts (entity_id, ts, doc)
SELECT (g % 50) + 1,
       DATE '2025-01-01' + (g % 30),
       jsonb_build_object('m', jsonb_build_object('k1', (g % 10)::float8))
FROM generate_series(1, 2000) g;

VACUUM (FREEZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

CREATE INDEX scope_a_idx ON facts USING sift_scope (entity_id, ts)
  WITH (base=facts_col, pairs='mem1(entity_id, scope_a) using mem1_pairs', measures='doc.m.*: [6.0, 8.0]')
  WHERE deleted_at IS NULL;

-- Bidirectional EXCEPT ALL parity check.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT count(*)::bigint AS n, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE scope_a = 1);

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT count(*)::bigint AS n, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE scope_a = 1);

DO $$
DECLARE
  d1 bigint;
  d2 bigint;
BEGIN
  SELECT count(*) INTO d1 FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t;
  SELECT count(*) INTO d2 FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION 'PARITY FAILED: on-off=% off-on=%', d1, d2;
  END IF;
END $$;
COMMIT;

SELECT relation, kind, segments, rows, round(util_pct, 1) AS util_pct, b_per_row, structure
FROM sift.indexes
WHERE kind IN ('sift_col', 'sift_preagg', 'sift_scope')
ORDER BY relation::text;

DO $$
DECLARE
  r record;
  bad text := '';
BEGIN
  FOR r IN
    SELECT relation::text AS rel, kind, structure
    FROM sift.indexes
    WHERE kind IN ('sift_preagg', 'sift_scope')
    ORDER BY 1
  LOOP
    -- sift.indexes formats Format 2 derived indexes with format('L0:%s L1:%s L2:%s (%s partns)', ...)
    -- over NULL l0_parts/l1_parts/l2_parts/partitions, rendering the broken string 'L0: L1: L2: ( partns)'.
    IF r.structure LIKE '%L0: %' OR r.structure LIKE '%( partns)%' THEN
      bad := bad || format('%s(kind=%s structure=%L); ', r.rel, r.kind, r.structure);
    END IF;
  END LOOP;

  IF bad <> '' THEN
    RAISE EXCEPTION '[indexes_view_blank_derived_structure] sift.indexes renders blank L0/L1/L2/partns template for derived indexes: %', bad;
  END IF;
END $$;

DROP TABLE facts;
DROP TABLE mem1;
DROP EXTENSION pg_sift;
