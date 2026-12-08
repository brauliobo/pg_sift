-- sift_table HTAP parity:
-- 1. 50K-row UPDATE without relation-wide ExclusiveLock / AccessExclusiveLock escalation.
-- 2. UNIQUE index on >16,384-row part covered by persistent per-part Bloom (no full scan) + dup rejection.
-- 3. Vblock recycling stops monotonic VM bloat across delete + VACUUM + insert cycles.
-- 4. Widened col_delta admission (3/4 columns updated in-place without row move).
-- 5. Inline SIFT_PROJ_AGG maintenance + date_trunc nbins matching + planner cost visibility.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

-- 1. 50,000-row UPDATE on unpartitioned sift_table without relation-wide lock escalation.
CREATE TABLE facts (id int, entity_id int, metric bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, g % 50, g FROM generate_series(1, 50000) g;
BEGIN;
UPDATE facts SET metric = metric + 1;
SELECT count(*) = 0 AS no_rel_lock_escalation
FROM pg_locks
WHERE relation = 'facts'::regclass
  AND mode IN ('ExclusiveLock', 'AccessExclusiveLock', 'ShareRowExclusiveLock');
COMMIT;
SELECT count(*) = 50000 AS facts_rows_ok, sum(metric) = 1250075000 AS facts_sum_ok FROM facts;
DROP TABLE facts;

-- 2. UNIQUE index on >16,384-row part: persistent Bloom covers >16K part across fresh connections & enforces uniqueness.
CREATE TABLE entities (id int, code int, metric int) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entities_code_uniq ON entities USING sift_col (code);
INSERT INTO entities SELECT g, g, g % 10 FROM generate_series(1, 20000) g;
SELECT max(rows) > 16384 AS has_large_part FROM sift.parts('entities_code_uniq') WHERE kind = 'immutable';
SELECT value AS bloom_stores_0 FROM sift._test_read_stats() WHERE key = 'uniq_bloom_stores' \gset
INSERT INTO entities SELECT g, g, g % 10 FROM generate_series(20001, 20500) g;
SELECT value > :bloom_stores_0 AS bloom_published_to_shm FROM sift._test_read_stats() WHERE key = 'uniq_bloom_stores';
-- Reconnect as a fresh backend (empty private cache) and verify sift_uniq_bloom_1 hits on non-duplicate inserts.
\c -
\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SELECT value AS bloom_hits_0 FROM sift._test_read_stats() WHERE key = 'uniq_bloom_hits' \gset
INSERT INTO entities SELECT g, g, g % 10 FROM generate_series(20501, 21000) g;
SELECT value > :bloom_hits_0 AS fresh_conn_bloom_hit FROM sift._test_read_stats() WHERE key = 'uniq_bloom_hits';
DO $$
BEGIN
	INSERT INTO entities VALUES (99999, 10000, 1);
	RAISE EXCEPTION 'expected unique_violation';
EXCEPTION WHEN unique_violation THEN
	NULL;
END $$;
SELECT count(*) = 21000 AS uniq_rows_ok FROM entities;
DROP TABLE entities;

-- 3. Vblock recycling stops monotonic VM bloat across delete + VACUUM + insert cycles.
CREATE TABLE items (id int, metric int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, g FROM generate_series(1, 5000) g;
DELETE FROM items;
VACUUM items;
INSERT INTO items SELECT g, g FROM generate_series(1, 5000) g;
DELETE FROM items;
VACUUM items;
SELECT (4294967294 - vblocks_left) AS used_c2 FROM sift.space('items') \gset
INSERT INTO items SELECT g, g FROM generate_series(1, 5000) g;
DELETE FROM items;
VACUUM items;
INSERT INTO items SELECT g, g FROM generate_series(1, 5000) g;
SELECT (4294967294 - vblocks_left) <= :used_c2 + 4 AS vblocks_recycled,
       count(*) = 5000 AS items_rows_ok
FROM items, sift.space('items') GROUP BY vblocks_left;
DROP TABLE items;
-- An aborted insert leaves its index entries: VACUUM never recycles its vblocks to rows the entries would name under other keys, so the upsert inserts every key.
CREATE TABLE keyed (pk int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO keyed SELECT g, g FROM generate_series(1, 1000) g;
VACUUM keyed;
BEGIN;
INSERT INTO keyed SELECT g, g FROM generate_series(2001, 2007) g;
ROLLBACK;
VACUUM keyed;
INSERT INTO keyed SELECT g, 0 FROM generate_series(1990, 2010) g ON CONFLICT DO NOTHING;
SELECT count(*) = 1021 AS upsert_after_abort_ok FROM keyed;
DROP TABLE keyed;

-- 4. Widened col_delta admission: updating 3 of 4 columns (75% ratio) preserves ctid in place.
CREATE TABLE dims (id int, c1 int, c2 int, c3 int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT g, g, g * 2, g * 3 FROM generate_series(1, 500) g;
SELECT sift.promote('dims') >= 0 AS promoted;
SELECT ctid AS ctid_before FROM dims WHERE id = 10 \gset
UPDATE dims SET c1 = c1 + 1, c2 = c2 + 2, c3 = c3 + 3 WHERE id = 10;
SELECT ctid::text = :'ctid_before' AS col_delta_in_place,
       c1 = 11 AND c2 = 22 AND c3 = 33 AS col_delta_vals_ok
FROM dims WHERE id = 10;
DROP TABLE dims;

-- 5. Inline SIFT_PROJ_AGG + date_trunc nbins matching + planner cost visibility.
CREATE TABLE event_facts (id int, entity_id int, event_ts timestamp, metric bigint) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.create_projection('event_facts', 'daily_metrics', 'GROUP BY date_trunc(''day'', event_ts), entity_id MEASURES count(*), sum(metric)');
INSERT INTO event_facts
SELECT g, g % 10, timestamp '2026-01-01 00:00:00' + ((g % 30) * interval '1 day') + ((g % 24) * interval '1 hour'), g % 100
FROM generate_series(1, 10000) g;

-- Inline maintenance populated daily_metrics on write without VACUUM or refresh_projection.
SELECT rows > 0 AS inline_proj_populated FROM sift.secondary_projections WHERE name = 'daily_metrics';

CREATE FUNCTION pg_temp.plan_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN (j->0->'Plan'->>'Total Cost')::float8;
END $$;

CREATE FUNCTION pg_temp.uses_proj(q text, pname text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text; hit boolean := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		hit := hit OR l LIKE '%Projection: ' || pname || '%';
	END LOOP;
	RETURN hit;
END $$;

CREATE FUNCTION pg_temp.agg_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (%s) r', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (%s) r', q) INTO b;
	RETURN a = b;
END $$;

SELECT pg_temp.uses_proj('SELECT date_trunc(''day'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2', 'daily_metrics') AS uses_day_proj,
       pg_temp.uses_proj('SELECT date_trunc(''month'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2', 'daily_metrics') AS uses_month_rollup,
       NOT pg_temp.uses_proj('SELECT date_trunc(''second'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2', 'daily_metrics') AS rejects_finer_trunc,
       pg_temp.agg_parity('SELECT date_trunc(''day'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS day_parity,
       pg_temp.agg_parity('SELECT date_trunc(''month'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS month_parity,
       pg_temp.agg_parity('SELECT date_trunc(''second'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS sec_parity;

SELECT pg_temp.plan_cost('SELECT date_trunc(''day'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS cost_with_proj \gset

-- UPDATE, DELETE, and rolled-back INSERT must leave zero ghost counts and keep exact parity.
UPDATE event_facts SET metric = metric + 10 WHERE id % 20 = 0;
DELETE FROM event_facts WHERE id % 25 = 0;
BEGIN;
INSERT INTO event_facts
SELECT 20000 + g, g % 10, timestamp '2026-01-05 12:00:00', 500
FROM generate_series(1, 200) g;
ROLLBACK;

SELECT count(*) = 9600 AS no_ghost_rows_after_rollback,
       pg_temp.agg_parity('SELECT date_trunc(''day'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS day_parity_after_dml,
       pg_temp.agg_parity('SELECT date_trunc(''month'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS month_parity_after_dml,
       pg_temp.agg_parity('SELECT date_trunc(''second'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS sec_parity_after_dml
FROM event_facts;

SELECT sift.drop_projection('event_facts', 'daily_metrics') AS dropped_proj;
SELECT pg_temp.plan_cost('SELECT date_trunc(''day'', event_ts), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2') AS cost_without_proj \gset
SELECT :cost_with_proj < :cost_without_proj AS planner_sees_proj_cost;

DROP TABLE event_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
