-- Format 2.0 O(1) diagnostics (sift.col_leaves, sift.col_index_info), F2 telemetry in sift.stats(), and sift.col_rollup_misses().
CREATE EXTENSION IF NOT EXISTS dblink;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION stat(n text) RETURNS bigint LANGUAGE sql AS
$$ SELECT coalesce((SELECT value FROM sift.stats(local => true) WHERE name = n), 0) $$;

CREATE FUNCTION idx_fetches(idx regclass, q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE before bigint; after bigint;
BEGIN
	SELECT pg_stat_get_xact_blocks_fetched(idx) INTO before;
	EXECUTE q;
	SELECT pg_stat_get_xact_blocks_fetched(idx) INTO after;
	RETURN after - before;
END $$;

-- 1. Small single-granule index (no SEC_COL_STATS): leaves census and dict_bytes
CREATE TABLE facts_small (entity_id int, event_date date, code text, metrics int);
INSERT INTO facts_small
SELECT i, date '2025-01-01' + (i % 30), 'c-' || (i % 20), i % 100
FROM generate_series(1, 300) i;
CREATE INDEX facts_small_idx ON facts_small USING sift_col (entity_id, event_date, code, metrics);
VACUUM (FREEZE, ANALYZE) facts_small;

SELECT leaf, path, type,
       const_chunks + for_chunks + pack_chunks + codec_chunks + inline_chunks AS nchunks,
       chunk_bytes > 0 AS has_bytes,
       dict_bytes >= 0 AS valid_dict
FROM sift.col_leaves('facts_small_idx')
ORDER BY leaf;

-- 2. Multi-granule index with >128 KB dictionary: O(1) col_leaves and col_index_info with low buffer reads
CREATE TABLE facts (entity_id int, event_date date, code text, metrics int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, date '2025-01-01' + (i % 90),
       'code-' || lpad((i % 4500)::text, 5, '0') || '-' || repeat('x', 24),
       i % 100, repeat('p', 64)
FROM generate_series(1, 17000) i;
CREATE INDEX facts_idx ON facts USING sift_col (entity_id, event_date, code, metrics) WITH (preagg = 'cube(metrics)');
VACUUM (FREEZE, ANALYZE) facts;

-- Warm relcache and plan snapshot before measuring diagnostic buffer fetches
SELECT count(*) FROM sift.col_leaves('facts_idx');
SELECT count(*) FROM sift.col_index_info('facts_idx');

SELECT leaf, path, type,
       const_chunks + for_chunks + pack_chunks + codec_chunks + inline_chunks AS nchunks,
       chunk_bytes > 0 AS has_bytes,
       (path = 'code') = (dict_bytes > 0) AS dict_bytes_on_text
FROM sift.col_leaves('facts_idx')
ORDER BY leaf;

SELECT units = 3 AS exact_granules,
       preagg_bytes > 0 AS has_preagg_bytes,
       preagg_units = units AS exact_preagg_units
FROM sift.col_index_info('facts_idx');

-- O(1) metadata reads: neither col_leaves nor col_index_info scans the data granules or full SEC_GRANULE_DIR
SELECT idx_fetches('facts_idx', 'SELECT count(*) FROM sift.col_leaves(''facts_idx'')') < 25 AS leaves_low_reads,
       idx_fetches('facts_idx', 'SELECT count(*) FROM sift.col_index_info(''facts_idx'')') < 15 AS info_low_reads;

-- 3. Shredded JSONB index: col_leaves reports real dict_bytes and chunk counts per shredded path
CREATE TABLE facts_json (entity_id int, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts_json
SELECT i, jsonb_build_object('code', 'jc-' || md5((i % 200)::text), 'val', i % 50)
FROM generate_series(1, 17000) i;
CREATE INDEX facts_json_idx ON facts_json USING sift_col (entity_id, metrics)
	WITH (paths = 'metrics.code text, metrics.val int4');
VACUUM (FREEZE, ANALYZE) facts_json;

SELECT path, kind, type,
       const_chunks + for_chunks + pack_chunks + codec_chunks + inline_chunks AS nchunks,
       chunk_bytes > 0 AS has_bytes,
       (path = 'metrics.code') = (dict_bytes > 0) AS json_dict_bytes
FROM sift.col_leaves('facts_json_idx')
ORDER BY leaf;

-- 4. F2 telemetry in sift.stats(): leaf_stats_*, dict_shared_*, rows_dirty_units, maintenance_asks
SELECT sift.stats_reset();
SET sift.agg_force = on;

-- First plan and execution in this session: builds leaf_stats and parses >128 KB dictionary into shared ring
SELECT count(*) FROM (SELECT code, count(*) FROM facts WHERE metrics = 10 GROUP BY code) q;
SELECT stat('leaf_stats_checked') > 0 AS leaf_checked,
       stat('leaf_stats_dir_read') > 0 AS leaf_dir_read,
       stat('leaf_stats_built') > 0 AS leaf_built,
       stat('dict_shared_misses') > 0 AS dict_missed;

-- When prior cluster traffic wrapped the shared dict ring, 2-hit ghost admission defers s1's first write;
-- run a second admission read from a fresh backend so s2 deterministically hits the shared dictionary cache.
DO $$
BEGIN
	IF stat('dict_shared_held') > 0 THEN
		PERFORM dblink_connect('s1b', format('dbname=%s user=%s', current_database(), current_user));
		PERFORM dblink_exec('s1b', 'SET client_min_messages = warning; SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on;');
		PERFORM count(*) FROM dblink('s1b', 'SELECT count(*) FROM (SELECT code, count(*) FROM facts WHERE metrics = 10 GROUP BY code) q') AS t(c bigint);
		PERFORM dblink_disconnect('s1b');
	END IF;
END $$;

-- Second plan in same session: leaf_stats cached, no dir_read or rebuild
SELECT sift.stats_reset();
EXPLAIN (COSTS OFF) SELECT code, count(*) FROM facts WHERE metrics = 10 GROUP BY code;
SELECT stat('leaf_stats_checked') > 0 AS leaf_checked_again,
       stat('leaf_stats_dir_read') = 0 AS leaf_not_reread,
       stat('leaf_stats_built') = 0 AS leaf_not_rebuilt;

-- Second concurrent backend session: hits shared manifest snapshot and shared dictionary cache
SELECT dblink_connect('s2', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('s2', 'SET client_min_messages = warning; SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on;');
SELECT count(*) FROM dblink('s2', 'SELECT count(*) FROM (SELECT code, count(*) FROM facts WHERE metrics = 10 GROUP BY code) q') AS t(c bigint);
SELECT (SELECT value > 0 FROM dblink('s2', 'SELECT value FROM sift.stats(local => true) WHERE name = ''leaf_stats_checked''') AS t(value bigint)) AS s2_leaf_checked,
       (SELECT value > 0 FROM dblink('s2', 'SELECT value FROM sift.stats(local => true) WHERE name = ''leaf_stats_shared''') AS t(value bigint)) AS s2_leaf_shared,
       (SELECT value > 0 FROM dblink('s2', 'SELECT value FROM sift.stats(local => true) WHERE name = ''dict_shared_hits''') AS t(value bigint)) AS s2_dict_shared_hit;
SELECT dblink_disconnect('s2');

-- Dirty units & maintenance_asks (2% delete leaves deletion vectors so scans count rows_dirty_units)
DELETE FROM facts WHERE entity_id % 50 = 0;
VACUUM facts;
SELECT sift.stats_reset();
SELECT sum(metrics) > 0 AS scanned_dirty FROM facts WHERE metrics % 2 = 0;
SELECT stat('rows_dirty_units') > 0 AS dirty_units_counted;

SELECT sift.stats_reset();
SET sift.async_maintenance = on;
INSERT INTO facts
SELECT 20000 + i, date '2025-02-01', 'new-' || i, i % 10, repeat('y', 64)
FROM generate_series(1, 50) i;
DELETE FROM facts WHERE entity_id % 4 = 0;
RESET sift.async_maintenance;
SELECT stat('maintenance_asks') > 0 AS maint_asked;

-- 5. sift.col_rollup_misses() and units_no_rollup on F2 preagg fallbacks
CREATE TABLE facts_np (entity_id int, event_date date, metrics int) WITH (autovacuum_enabled = false);
INSERT INTO facts_np SELECT i, date '2025-01-01' + (i % 10), i % 50 FROM generate_series(1, 17000) i;
CREATE INDEX facts_np_idx ON facts_np USING sift_col (entity_id, event_date, metrics) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts_np;

SELECT sift.stats_reset();
SELECT event_date, count(*), sum(metrics) FROM facts_np GROUP BY 1 ORDER BY 1;
SELECT entity_id % 5 AS b, count(*) FROM facts_np GROUP BY 1 ORDER BY 1;
SELECT rel::text, reason, fixable, scans >= 1 AS has_scans, units >= 1 AS has_units
FROM sift.col_rollup_misses()
ORDER BY rel::text, reason;
SELECT stat('units_no_rollup') >= 6 AS has_units_no_rollup;

DROP TABLE facts_small, facts, facts_json, facts_np;
DROP FUNCTION stat(text), idx_fetches(regclass, text);
DROP EXTENSION dblink;
