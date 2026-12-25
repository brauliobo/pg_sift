-- Derived idle tail relocation and tail metadata slab rehome must shrink
-- indexes whose tail metadata slab has unextended free blocks past physical EOF
-- (meta.high_water > RelationGetNumberOfBlocks).

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
  id  int  PRIMARY KEY,
  d   date NOT NULL,
  k1  int  NOT NULL,
  k2  text NOT NULL,
  val int  NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
       date '2025-01-01' + ((i - 1) / 600),
       (i % 200),
       'k_' || lpad((i % 20000)::text, 8, '0'),
       (i % 1000) + 1
FROM generate_series(1, 72000) i; -- spans multiple slabs to exercise idle tail slab shrink

VACUUM FREEZE facts;

CREATE INDEX col_idx ON facts USING sift_col (d, k1, k2, val)
  WITH (key_order = 'd, k1', time_slice = '1 day', preagg = 'off');

CREATE INDEX preagg_g ON facts USING sift_preagg (k1, k2) INCLUDE (val)
  WITH (granularity = 'granule');

CREATE INDEX preagg_p ON facts USING sift_preagg (k1, k2) INCLUDE (val)
  WITH (granularity = 'part');

CREATE INDEX proj_a ON facts USING sift_proj (k2, d) INCLUDE (k1, val);

-- Drop oldest 100 of 120 daily slices so surviving parts remain in the tail
-- metadata slab above freed lower extents while meta.high_water exceeds EOF.
DELETE FROM facts WHERE d < date '2025-01-01' + 100;
VACUUM facts;

SELECT status FROM sift.maintain('col_idx');

CREATE TEMP TABLE pre_maint AS
SELECT relation::text AS rel, size_bytes, free_bytes, reusable_bytes
FROM sift.status()
WHERE relation::text IN ('preagg_g', 'preagg_p', 'proj_a');

SELECT status FROM sift.maintain('preagg_g');
SELECT status FROM sift.maintain('preagg_p');
SELECT status FROM sift.maintain('proj_a');

SELECT status FROM sift.maintain('preagg_g');
SELECT status FROM sift.maintain('preagg_p');
SELECT status FROM sift.maintain('proj_a');

-- Every derived index must shrink and stay at or below 20% free space.
SELECT b.rel,
       a.size_bytes < b.size_bytes AS shrank,
       a.free_bytes * 5 <= a.size_bytes AS free_ok,
       a.reusable_bytes * 5 <= a.size_bytes AS reusable_ok
FROM pre_maint b
JOIN sift.status() a ON a.relation::text = b.rel
ORDER BY b.rel;

-- Structural integrity check on all three derived indexes.
SELECT rel, (SELECT count(*) FROM sift.check(rel::regclass, true)) AS problems
FROM (VALUES ('preagg_g'), ('preagg_p'), ('proj_a')) AS v(rel)
ORDER BY rel;

-- Exact parity against heap for both preagg and projection reads.
DO $$
DECLARE
  agg_diffs int;
  proj_diffs int;
BEGIN
  CREATE TEMP TABLE sift_agg AS
  SELECT k1, count(*) AS cnt, sum(val) AS s
  FROM facts
  WHERE k1 < 20
  GROUP BY k1;

  CREATE TEMP TABLE sift_proj AS
  SELECT k2, d, k1, val
  FROM facts
  WHERE k2 BETWEEN 'k_00000001' AND 'k_00000100'
  ORDER BY k2, d, k1, val;

  SET LOCAL sift.enable_scan = off;

  CREATE TEMP TABLE heap_agg AS
  SELECT k1, count(*) AS cnt, sum(val) AS s
  FROM facts
  WHERE k1 < 20
  GROUP BY k1;

  CREATE TEMP TABLE heap_proj AS
  SELECT k2, d, k1, val
  FROM facts
  WHERE k2 BETWEEN 'k_00000001' AND 'k_00000100'
  ORDER BY k2, d, k1, val;

  SELECT count(*) INTO agg_diffs FROM (
    (SELECT * FROM sift_agg EXCEPT ALL SELECT * FROM heap_agg)
    UNION ALL
    (SELECT * FROM heap_agg EXCEPT ALL SELECT * FROM sift_agg)
  ) d;

  SELECT count(*) INTO proj_diffs FROM (
    (SELECT * FROM sift_proj EXCEPT ALL SELECT * FROM heap_proj)
    UNION ALL
    (SELECT * FROM heap_proj EXCEPT ALL SELECT * FROM sift_proj)
  ) d;

  IF agg_diffs <> 0 OR proj_diffs <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: agg=% proj=%', agg_diffs, proj_diffs;
  END IF;
END $$;

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
