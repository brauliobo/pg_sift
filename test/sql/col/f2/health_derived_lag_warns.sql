\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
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
FROM generate_series(1, 20000) g;

VACUUM (FREEZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

CREATE INDEX scope_a_idx ON facts USING sift_scope (entity_id, ts)
  WITH (base=facts_col, pairs='mem1(entity_id, scope_a) using mem1_pairs', measures='doc.m.*: [6.0, 8.0]')
  WHERE deleted_at IS NULL;

-- Establish a recent last_maint_at on both derived indexes (normal steady-state after a real refresh).
UPDATE facts SET doc = jsonb_build_object('m', jsonb_build_object('k1', 5.0)) WHERE id <= 10;
VACUUM facts;
SELECT * FROM sift.maintain('facts_col');
SELECT * FROM sift.maintain('preagg_day');
SELECT * FROM sift.maintain('scope_a_idx');

-- Insert 20,000 new rows (100% growth >> refresh_threshold 1000 + 0.01 * 20000 = 1200)
-- and advance the base index while leaving derived indexes unrefreshed.
INSERT INTO facts (entity_id, ts, doc)
SELECT (g % 50) + 1,
       DATE '2025-02-01' + (g % 30),
       jsonb_build_object('m', jsonb_build_object('k1', 9.0))
FROM generate_series(1, 20000) g;
SELECT * FROM sift.maintain('facts_col');

SELECT s.relation,
       s.am,
       s.live_rows,
       s.dirty_rows > 1200 AS dirty_over_budget,
       s.dirty_granules > 0 AS has_dirty_granules,
       h.severity,
       h.check_name
FROM sift.status() s
JOIN sift.health() h ON h.relation = s.relation AND h.check_name = 'derived_lag'
WHERE s.am IN ('sift_preagg', 'sift_scope')
ORDER BY s.relation::text;

-- After maintaining both derived indexes, derived_lag clears and dirty_rows returns to 0.
SELECT * FROM sift.maintain('preagg_day');
SELECT * FROM sift.maintain('scope_a_idx');

SELECT s.relation,
       s.am,
       s.dirty_rows,
       s.dirty_granules,
       coalesce(h.severity, 'ok') AS severity
FROM sift.status() s
LEFT JOIN sift.health() h ON h.relation = s.relation AND h.check_name = 'derived_lag'
WHERE s.am IN ('sift_preagg', 'sift_scope')
ORDER BY s.relation::text;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
