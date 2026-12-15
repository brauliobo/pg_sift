-- RC9 Build-Speed Lanes B + E efficiency gates:
--   1. Untimed scope: consumer-aware member-first projection skips payload decode
--      on non-member granules (non_member_payload_decodes = 0, member_first_skips > 0).
--   2. Timed scope with sparse entity-month rejection: once entity-month drops as
--      sparse, build stops reading cubes for unowned single-member granules
--      (em_sparse_drops > 0, em_post_sparse_cube_reads = 0, non_member_payload_decodes = 0).
--   3. Timed scope with dense entity-month: entity-month completeness is preserved
--      for both scope-owned and non-scope entities, last-slot cache hits, and exact
--      EXCEPT ALL parity matches native PostgreSQL.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dim_entities (
    entity_id int PRIMARY KEY,
    bucket int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_pairs (
    entity_id int NOT NULL,
    scope_key int NOT NULL,
    PRIMARY KEY (entity_id, scope_key)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    cat int NOT NULL,
    event_date timestamptz NOT NULL,
    metric int NOT NULL,
    payload text NOT NULL
) WITH (autovacuum_enabled = false);

-- Populate 20 full granules (163,840 rows):
--   - Owned boundary entities: 1, 2, 10001, 10016 (total 16,384 rows -> granules 0..1 under key_order='id')
--   - Unowned sparse entities: 3..10000 (3 rows each = 29,994 rows -> triggers EM sparse rejection under key_order='entity_id, id')
--   - Unowned dense single-member entities: 10002..10015 (8,192 rows each = 114,688 rows -> 14 pure single-member granules)
--   - Unowned filler: entity 10015 extra 2,774 rows so total = 163,840 (20 full granules)
INSERT INTO dim_entities
SELECT e, e % 16 FROM generate_series(1, 10016) e;

INSERT INTO dim_pairs VALUES
    (1, 10), (2, 10), (2, 20), (10001, 20), (10016, 30);

-- Granules 0..1 under key_order='id': owned entities (16,384 rows)
INSERT INTO facts
SELECT i,
       (ARRAY[1, 2, 10001, 10016])[1 + (i % 4)],
       i % 8,
       timestamptz '2025-01-01' + ((i % 90) * interval '1 day'),
       (i % 500) + 1,
       'p' || (i % 64)
FROM generate_series(1, 16384) i;

-- Granules 2..19 under key_order='id': ONLY unowned entities (3..10000 and 10002..10015),
-- interleaved so each granule spans [min <= 10000, max >= 10002] across owned entity 10001:
-- zone-map range check passes on every granule, yet no member is owned.
INSERT INTO facts
SELECT 16384 + row_number() OVER (ORDER BY bucket, entity_id, ord) AS id,
       entity_id,
       cat,
       event_date,
       metric,
       payload
FROM (
    SELECT (e % 18) AS bucket,
           j AS ord,
           e AS entity_id,
           (e + j) % 8 AS cat,
           timestamptz '2025-01-01' + (((e + j) % 120) * interval '1 day') AS event_date,
           ((e * 7 + j) % 500) + 1 AS metric,
           's' || (e % 32) AS payload
    FROM generate_series(3, 10000) e, generate_series(1, 3) j
    UNION ALL
    SELECT ((j - 1) % 18) AS bucket,
           j AS ord,
           e AS entity_id,
           (e + j) % 8 AS cat,
           timestamptz '2025-01-01' + ((j % 4) * interval '31 days') AS event_date,
           ((e + j) % 500) + 1 AS metric,
           'd' || (j % 32) AS payload
    FROM generate_series(10002, 10015) e, generate_series(1, 8192) j
    UNION ALL
    SELECT ((j - 1) % 18) AS bucket,
           8192 + j AS ord,
           10015 AS entity_id,
           j % 8 AS cat,
           timestamptz '2025-02-01' + ((j % 20) * interval '1 day') AS event_date,
           (j % 500) + 1 AS metric,
           'x' || (j % 32) AS payload
    FROM generate_series(1, 2774) j
) u;

VACUUM ANALYZE dim_entities, dim_pairs, facts;

-- 1. Untimed scope: member-first projection skips payload columns on non-member granules
SELECT (sift._test_f2_scope_proj_em_stats(true)).non_member_payload_decodes >= 0 AS reset_ok;

CREATE INDEX facts_untimed_idx ON facts USING sift_col (id, entity_id, cat, metric, payload)
WITH (key_order = 'id', scope = 'scope_key: entity_id -> dim_pairs(entity_id, scope_key)');

SELECT non_member_payload_decodes = 0 AS zero_non_member_payload_decodes,
       member_first_skips >= 16 AS skipped_non_member_granules
FROM sift._test_f2_scope_proj_em_stats(true);

-- Exact EXCEPT ALL parity against native PG (untimed scope)
SET sift.agg_force = on;
SELECT count(*) AS untimed_diff_fwd FROM (
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
    EXCEPT ALL
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
) d;
SELECT count(*) AS untimed_diff_rev FROM (
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
    EXCEPT ALL
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
) d;
RESET sift.agg_force;

DROP INDEX facts_untimed_idx;

-- 2. Timed scope with sparse entity-month rejection:
--    key_order = 'entity_id, id' places entities 1..10000 first (triggering sparse EM drop),
--    followed by 14 pure single-member granules of unowned entities 10002..10015.
SELECT (sift._test_f2_scope_proj_em_stats(true)).non_member_payload_decodes >= 0 AS reset_ok;

CREATE INDEX facts_sparse_em_idx ON facts USING sift_col (id, entity_id, cat, event_date, metric, payload)
WITH (key_order = 'entity_id, id', scope = 'scope_key: entity_id -> dim_pairs(entity_id, scope_key)');

SELECT em_sparse_drops > 0 AS sparse_em_rejected,
       em_post_sparse_cube_reads = 0 AS zero_post_sparse_cube_reads,
       non_member_payload_decodes = 0 AS zero_non_member_payload_decodes
FROM sift._test_f2_scope_proj_em_stats(true);

-- Exact EXCEPT ALL parity against native PG (timed sparse-EM scope)
SET sift.agg_force = on;
SELECT count(*) AS sparse_em_diff_fwd FROM (
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
    EXCEPT ALL
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
) d;
SELECT count(*) AS sparse_em_diff_rev FROM (
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
    EXCEPT ALL
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     GROUP BY 1, 2)
) d;
RESET sift.agg_force;

DROP INDEX facts_sparse_em_idx;

-- 3. Timed scope with dense entity-month: completeness preserved for ALL entities
--    (including non-scope-key entities) and last-slot cache hits on clustered runs.
TRUNCATE facts, dim_pairs;

INSERT INTO dim_pairs
SELECT e, 1 + (e % 3) FROM generate_series(1, 8) e;

-- 16 full granules (131,072 rows): 64 entities x 4 months x 512 rows each.
-- Each granule holds 4 entities in contiguous 2,048-row runs (impure granules, high slot-cache locality).
INSERT INTO facts
SELECT ((g * 8192) + (slot * 2048) + r) AS id,
       (g * 4 + slot + 1) AS entity_id,
       r % 8 AS cat,
       timestamptz '2025-01-01' + (((r - 1) / 512) * interval '31 days') + ((r % 20) * interval '1 hour') AS event_date,
       ((g + slot + r) % 400) + 1 AS metric,
       'm' || (r % 16) AS payload
FROM generate_series(0, 15) g,
     generate_series(0, 3) slot,
     generate_series(1, 2048) r;

VACUUM ANALYZE facts, dim_pairs;

SELECT (sift._test_f2_scope_proj_em_stats(true)).em_slot_cache_hits >= 0 AS reset_ok,
       (sift._test_f2_scope_pack_stats(true)).entity_month_packed_bytes >= 0 AS pack_reset_ok;

CREATE INDEX facts_dense_em_idx ON facts USING sift_col (id, entity_id, cat, event_date, metric, payload)
WITH (key_order = 'id', scope = 'scope_key: entity_id -> dim_pairs(entity_id, scope_key)');

SELECT em_sparse_drops = 0 AS em_kept_live,
       em_post_sparse_cube_reads = 0 AS zero_post_sparse_cube_reads,
       non_member_payload_decodes = 0 AS zero_non_member_payload_decodes,
       em_slot_cache_hits > 100000 AS slot_cache_active
FROM sift._test_f2_scope_proj_em_stats(true);

-- Verify entity-month summary is present and complete, and both scope-owned and
-- non-scope entities match native PG with EXCEPT ALL.
SELECT entity_month_packed_bytes > 0 AS em_section_present
FROM sift._test_f2_scope_pack_stats(true);

SET sift.agg_force = on;
SELECT count(*) AS dense_scope_diff_fwd FROM (
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     WHERE f.event_date >= timestamptz '2025-01-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1, 2)
    EXCEPT ALL
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     WHERE f.event_date >= timestamptz '2025-01-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1, 2)
) d;
SELECT count(*) AS dense_scope_diff_rev FROM (
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f JOIN dim_pairs p ON p.entity_id = f.entity_id
     WHERE f.event_date >= timestamptz '2025-01-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1, 2)
    EXCEPT ALL
    (SELECT p.scope_key, f.cat, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
     WHERE f.event_date >= timestamptz '2025-01-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1, 2)
) d;

-- Non-scope-key entities (9..64) queried directly via entity-month completeness
SELECT count(*) AS dense_non_scope_em_diff_fwd FROM (
    (SELECT f.entity_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f
     WHERE f.entity_id IN (10, 25, 40, 64)
       AND f.event_date >= timestamptz '2025-02-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1)
    EXCEPT ALL
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT f.entity_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f
     WHERE f.entity_id IN (10, 25, 40, 64)
       AND f.event_date >= timestamptz '2025-02-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1)
) d;
SELECT count(*) AS dense_non_scope_em_diff_rev FROM (
    (WITH f AS MATERIALIZED (SELECT * FROM facts)
     SELECT f.entity_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM f
     WHERE f.entity_id IN (10, 25, 40, 64)
       AND f.event_date >= timestamptz '2025-02-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1)
    EXCEPT ALL
    (SELECT f.entity_id, count(*) AS cnt, sum(f.metric) AS sm, max(f.event_date) AS mx
     FROM facts f
     WHERE f.entity_id IN (10, 25, 40, 64)
       AND f.event_date >= timestamptz '2025-02-01' AND f.event_date < timestamptz '2025-04-01'
     GROUP BY 1)
) d;
RESET sift.agg_force;

SELECT count(*) AS check_problems FROM sift.check('facts_dense_em_idx');

DROP INDEX facts_dense_em_idx;
DROP TABLE facts, dim_pairs, dim_entities;
DROP EXTENSION pg_sift_test, pg_sift;
