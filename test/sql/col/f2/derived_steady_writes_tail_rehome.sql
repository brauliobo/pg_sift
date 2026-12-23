-- Steady changing sift.maintain() passes on a derived index must still rehome
-- unpinned tail metadata slabs and shrink the relation without waiting for an
-- idle maintain pass, while keeping sift.check() clean and read-back parity exact.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE dsw_facts (
	id bigint NOT NULL,
	entity_id int NOT NULL,
	ts date NOT NULL,
	deleted_at timestamptz,
	d1 int NOT NULL,
	d2 int NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dsw_mem (
	entity_id int NOT NULL,
	scope_a int NOT NULL
);
CREATE INDEX dsw_mem_pairs ON dsw_mem (entity_id, scope_a);

INSERT INTO dsw_mem
SELECT e, ((e + k * 7) % 30) + 1
FROM generate_series(1, 100) e
CROSS JOIN generate_series(1, 3) k;

INSERT INTO dsw_facts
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

VACUUM dsw_facts;

CREATE INDEX dsw_col ON dsw_facts USING sift_col (id, entity_id, ts, deleted_at, d1, d2, doc)
	WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX dsw_scope ON dsw_facts USING sift_scope (entity_id, ts)
	WITH (base=dsw_col, pairs='dsw_mem(entity_id, scope_a) using dsw_mem_pairs', dims='d1, d2', measures='doc.m.*: [6.0, 8.0]')
	WHERE deleted_at IS NULL;

INSERT INTO dsw_facts
SELECT 6000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 4.0, 'k2', 5.0, 'k3', 6.0, 'k4', 7.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

INSERT INTO dsw_facts
SELECT 9000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 8.0, 'k2', 9.0, 'k3', 7.0, 'k4', 6.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

-- Delete earlier batches so reusable space sits below a tail metadata slab.
DELETE FROM dsw_facts WHERE id <= 9000;
VACUUM dsw_facts;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

CREATE TEMP TABLE dsw_pre AS
SELECT size_bytes, free_bytes, reusable_bytes
FROM sift.status('dsw_scope');

SELECT reusable_bytes * 100 >= size_bytes * 25 OR free_bytes * 100 < size_bytes * 20 AS pre_has_reusable
FROM dsw_pre;

-- Steady 1-row updates before every maintain (no idle maintain pass).
UPDATE dsw_facts SET d1 = (d1 + 1) % 10 WHERE id = 9001;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

UPDATE dsw_facts SET d1 = (d1 + 1) % 10 WHERE id = 9002;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

UPDATE dsw_facts SET d1 = (d1 + 1) % 10 WHERE id = 9003;
SELECT status FROM sift.maintain('dsw_col');
SELECT status FROM sift.maintain('dsw_scope');

CREATE TEMP TABLE dsw_post AS
SELECT size_bytes, free_bytes, reusable_bytes
FROM sift.status('dsw_scope');

SELECT (pre.reusable_bytes * 100 < pre.size_bytes * 25 OR post.size_bytes < pre.size_bytes) AS steady_shrank,
       post.free_bytes * 100 < post.size_bytes * 20 AS steady_low_free_pct
FROM dsw_pre pre, dsw_post post;

SELECT count(*) = 0 AS scope_check_clean FROM sift.check('dsw_scope', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE dsw_on ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM dsw_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM dsw_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE dsw_off ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM dsw_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM dsw_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SELECT (SELECT count(*) FROM (SELECT * FROM dsw_on EXCEPT ALL SELECT * FROM dsw_off) a)
     + (SELECT count(*) FROM (SELECT * FROM dsw_off EXCEPT ALL SELECT * FROM dsw_on) b) AS parity_diff;
COMMIT;

DROP TABLE dsw_pre, dsw_post, dsw_facts, dsw_mem CASCADE;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET client_min_messages;
DROP EXTENSION pg_sift;
