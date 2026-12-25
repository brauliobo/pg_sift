-- Idle sift.maintain() relocates tail parts for every derived access method
-- whose parts and ledger support it (sift_preagg, sift_scope, sift_proj),
-- reclaiming reusable space while keeping post-relocation reads exact.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  d1 int NOT NULL,
  d2 int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE mem1 (
  entity_id int NOT NULL,
  scope_a int NOT NULL
);
CREATE INDEX mem1_pairs ON mem1 (entity_id, scope_a);

INSERT INTO mem1
SELECT e, ((e + k * 7) % 30) + 1
FROM generate_series(1, 100) e
CROSS JOIN generate_series(1, 3) k;

INSERT INTO facts
SELECT g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         )
       )
FROM generate_series(1, 6000) g;

VACUUM facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, d1, d2, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts, d1)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

CREATE INDEX scope_a_idx ON facts USING sift_scope (entity_id, ts)
  WITH (base=facts_col, pairs='mem1(entity_id, scope_a) using mem1_pairs', dims='d1, d2', measures='doc.m.*: [6.0, 8.0]')
  WHERE deleted_at IS NULL;

CREATE INDEX proj_d1_idx ON facts USING sift_proj (d1, ts, entity_id, id)
  WITH (base=facts_col)
  WHERE deleted_at IS NULL;

-- Append two batches so earlier extents sit below newer tail extents.
INSERT INTO facts
SELECT 6000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 4.0, 'k2', 5.0, 'k3', 6.0, 'k4', 7.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');
SELECT status FROM sift.maintain('scope_a_idx');
SELECT status FROM sift.maintain('proj_d1_idx');

INSERT INTO facts
SELECT 9000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 8.0, 'k2', 9.0, 'k3', 7.0, 'k4', 6.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');
SELECT status FROM sift.maintain('scope_a_idx');
SELECT status FROM sift.maintain('proj_d1_idx');

-- Delete the first 9000 rows so old extents below the tail become reusable.
DELETE FROM facts WHERE id <= 9000;
VACUUM facts;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');
SELECT status FROM sift.maintain('scope_a_idx');
SELECT status FROM sift.maintain('proj_d1_idx');

-- Advance xid horizon so quarantined extents become reusable.
SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

CREATE TEMP TABLE pre_idle AS
SELECT relation::text AS rel, am, size_bytes, free_bytes, reusable_bytes, shrink_blocked_by
FROM sift.status()
WHERE am IN ('sift_preagg', 'sift_scope', 'sift_proj');

-- Run idle maintenance passes on all three derived kinds.
SELECT 'preagg' AS kind, i, status FROM generate_series(1, 4) i, sift.maintain('preagg_day');
SELECT 'scope'  AS kind, i, status FROM generate_series(1, 4) i, sift.maintain('scope_a_idx');
SELECT 'proj'   AS kind, i, status FROM generate_series(1, 4) i, sift.maintain('proj_d1_idx');
SELECT txid_current() > 0 AS xid3;
SELECT 'scope'  AS kind, i, status FROM generate_series(5, 6) i, sift.maintain('scope_a_idx');
SELECT 'proj'   AS kind, i, status FROM generate_series(5, 6) i, sift.maintain('proj_d1_idx');

CREATE TEMP TABLE post_idle AS
SELECT relation::text AS rel, am, size_bytes, free_bytes, reusable_bytes, shrink_blocked_by
FROM sift.status()
WHERE am IN ('sift_preagg', 'sift_scope', 'sift_proj');

-- Bidirectional EXCEPT ALL parity check for scope_a_idx.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS n, round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.scope_a = 1)
GROUP BY f.d1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS n, round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM mem1 m WHERE m.scope_a = 1)
GROUP BY f.d1;

DO $$
DECLARE
  d1 bigint;
  d2 bigint;
BEGIN
  SELECT count(*) INTO d1 FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t;
  SELECT count(*) INTO d2 FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION 'SCOPE PARITY FAILED: on-off=% off-on=%', d1, d2;
  END IF;
END $$;
COMMIT;

-- Bidirectional EXCEPT ALL parity check for proj_d1_idx.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE proj_on ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS n, sum(f.id)::bigint AS sum_id
FROM facts f
WHERE f.deleted_at IS NULL AND f.d1 IN (1, 3, 5)
GROUP BY f.d1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE proj_off ON COMMIT DROP AS
SELECT f.d1, count(*)::bigint AS n, sum(f.id)::bigint AS sum_id
FROM facts f
WHERE f.deleted_at IS NULL AND f.d1 IN (1, 3, 5)
GROUP BY f.d1;

DO $$
DECLARE
  d1 bigint;
  d2 bigint;
BEGIN
  SELECT count(*) INTO d1 FROM (SELECT * FROM proj_on EXCEPT ALL SELECT * FROM proj_off) t;
  SELECT count(*) INTO d2 FROM (SELECT * FROM proj_off EXCEPT ALL SELECT * FROM proj_on) t;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION 'PROJ PARITY FAILED: on-off=% off-on=%', d1, d2;
  END IF;
END $$;
COMMIT;

DO $$
DECLARE
  r record;
  a record;
BEGIN
  FOR r IN SELECT * FROM pre_idle ORDER BY rel LOOP
    SELECT * INTO a FROM post_idle WHERE rel = r.rel;
    IF r.reusable_bytes * 100 >= r.size_bytes * 25 THEN
      IF a.size_bytes >= r.size_bytes OR a.free_bytes * 100 >= a.size_bytes * 20 THEN
        RAISE EXCEPTION '% (%) failed to shrink idle tail: size % -> %, free % -> % (% pct), reusable % -> %',
          r.rel, r.am, r.size_bytes, a.size_bytes, r.free_bytes, a.free_bytes,
          round(100.0 * a.free_bytes / NULLIF(a.size_bytes, 0), 1),
          r.reusable_bytes, a.reusable_bytes;
      END IF;
    END IF;
  END LOOP;
  SELECT * INTO r FROM pre_idle WHERE rel = 'scope_a_idx';
  SELECT * INTO a FROM post_idle WHERE rel = 'scope_a_idx';
  IF r.reusable_bytes * 100 >= r.size_bytes * 25 THEN
    IF a.size_bytes >= r.size_bytes OR a.free_bytes * 100 >= a.size_bytes * 20 THEN
      RAISE EXCEPTION 'scope_a_idx idle maintain failed to shrink: size % -> %, free % -> %',
        r.size_bytes, a.size_bytes, r.free_bytes, a.free_bytes;
    END IF;
  ELSIF a.free_bytes * 100 >= a.size_bytes * 20 THEN
    RAISE EXCEPTION 'scope_a_idx failed to stay compact: size % -> %, free % -> %',
      r.size_bytes, a.size_bytes, r.free_bytes, a.free_bytes;
  END IF;
END $$;

SELECT rel,
       pre_size > post_size AS shrank,
       post_free * 100 < post_size * 20 AS low_free_pct
FROM (
  SELECT p.rel,
         p.size_bytes AS pre_size,
         a.size_bytes AS post_size,
         a.free_bytes AS post_free
  FROM pre_idle p
  JOIN post_idle a USING (rel)
) s
ORDER BY rel;

DROP TABLE facts CASCADE;
DROP TABLE mem1 CASCADE;
DROP EXTENSION pg_sift CASCADE;
