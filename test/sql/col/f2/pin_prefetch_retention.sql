-- Multi-part metadata pin retention and selective small-window prefetch under default work_mem (4MB) and backend_cache_kb (32MB):
-- (a) Part metadata pins (gdir, zones, dv, exc) across 32 parts survive consecutive scans without eviction thrashing.
-- (b) Selective sparse and multi-granule scans with 2-15 page windows issue async prefetch, while 1-granule point reads skip it.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET work_mem = '4MB';
SET sift.backend_cache_kb = '32MB';
SET sift.test_limits = 'f2_granule_rows=512';
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.exec_buffers(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	     + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
END $$;

CREATE FUNCTION pg_temp.aio_metrics(q text, OUT batches bigint, OUT blocks bigint, OUT prefetched bigint, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	c bigint[];
	fast jsonb;
	plain jsonb;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
	c := sift._test_f2_scan_counters(true);
	SELECT x INTO n
	FROM jsonb_path_query(j, 'lax $.** ? (@."Sift"."I/O and Memory"."Async Read Batches" >= 0)') x
	LIMIT 1;
	batches := coalesce((n->'Sift'->'I/O and Memory'->>'Async Read Batches')::bigint, 0);
	blocks := coalesce((n->'Sift'->'I/O and Memory'->>'Async Read Blocks')::bigint, 0);
	prefetched := coalesce(c[12], 0);
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO fast;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO plain;
	SET LOCAL sift.enable_agg = on;
	parity := fast IS NOT DISTINCT FROM plain;
END $$;

-- (a) 32-part native sift_table carrying gdir, zones, dv, and exc under work_mem = 4MB, backend_cache_kb = 32MB.
CREATE TABLE mp_tbl (
	id int NOT NULL,
	grp int NOT NULL,
	val int NOT NULL,
	doc jsonb NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('mp_tbl', 'paths', 'doc.k int') IS NOT NULL AS paths_option_set;

SELECT format(
	'INSERT INTO mp_tbl SELECT %s * 10000 + g, g %% 16, g * 3, CASE WHEN g = 1 THEN ''{"k": "exc"}''::jsonb ELSE jsonb_build_object(''k'', g %% 100) END FROM generate_series(1, 2000) g;',
	b)
FROM generate_series(1, 32) b \gexec

-- Create deletion vectors across all 32 parts so each pin loads gdir, zones, dv, and exc.
DELETE FROM mp_tbl WHERE id % 500 = 5;

SELECT count(*) >= 24 AS tbl_has_24plus_parts
FROM sift.parts('mp_tbl') WHERE kind = 'immutable';
SELECT count(*) AS part_count
FROM sift.parts('mp_tbl') WHERE kind = 'immutable' \gset

-- Start from a clean backend cache, then run 3 consecutive scans.
SET sift.backend_cache_kb = 0;
SET sift.backend_cache_kb = '32MB';

SELECT pg_temp.exec_buffers('SELECT grp, count(*), sum(val) FROM mp_tbl WHERE grp < 8 AND (doc->>''k'') = ''42'' GROUP BY grp') AS b1 \gset
SELECT count(*) AS p1 FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin' \gset
SELECT pg_temp.exec_buffers('SELECT grp, count(*), sum(val) FROM mp_tbl WHERE grp < 8 AND (doc->>''k'') = ''42'' GROUP BY grp') AS b2 \gset
SELECT count(*) AS p2 FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin' \gset
SELECT pg_temp.exec_buffers('SELECT grp, count(*), sum(val) FROM mp_tbl WHERE grp < 8 AND (doc->>''k'') = ''42'' GROUP BY grp') AS b3 \gset

SELECT
	:p1 >= :part_count AS pins_retained_after_scan1,
	:p2 >= :part_count AS pins_retained_after_scan2,
	:b2 < :b1 AS warm_scan_avoids_metadata_rereads,
	:b3 <= :b2 AS consecutive_warm_scans_stay_flat;

-- Emptying the backend cache still releases every part pin cleanly.
SET sift.backend_cache_kb = 0;
SELECT count(*) = 0 AS cache_zero_evicts_all_pins
FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin';
SET sift.backend_cache_kb = '32MB';

-- (b1) Selective sparse scope scan with a 2-15 page window issues async prefetch.
CREATE TABLE sp_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO sp_groups
SELECT e, CASE WHEN e IN (10, 120, 240) THEN 1 ELSE 2 + (e % 30) END
FROM generate_series(1, 300) e;
CREATE INDEX sp_groups_col ON sp_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE sp_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	amount int NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO sp_facts
SELECT i,
       1 + ((i - 1) % 300),
       DATE '2025-01-01' + ((i - 1) % 180),
       (i * 13) % 1000,
       md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text)
FROM generate_series(1, 24000) i;
CREATE INDEX sp_facts_col ON sp_facts USING sift_col (id, entity_id, event_date, amount, payload)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> sp_groups(entity_id, group_id)');
VACUUM (FREEZE, ANALYZE) sp_facts, sp_groups;

-- Force uncached part so sparse_part runs with 3 kept granules spanning 2-15 pages.
SET sift.backend_cache_kb = 0;
SELECT
	parity AS sparse_scope_parity,
	prefetched >= 2 AND prefetched < 16 AS sparse_window_2_to_15_pages
FROM pg_temp.aio_metrics(
	'SELECT count(*), sum(f.amount), min(f.payload), max(f.payload)
	 FROM sp_facts f JOIN sp_groups g ON g.entity_id = f.entity_id
	 WHERE g.group_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01''');

-- (b2) Multi-granule whole-granule scan with 2-15 page window prefetches (aio_batches > 0),
-- while a 1-granule point read (< 16 pages) skips ReadStream overhead (aio_batches = 0).
DROP INDEX sp_facts_col;
CREATE INDEX sp_facts_col ON sp_facts USING sift_col (id, entity_id, event_date, amount, payload)
	WITH (key_order = 'entity_id, event_date');
SET sift.backend_cache_kb = '32MB';
SELECT
	parity AS multi_gran_parity,
	batches > 0 AS multi_gran_aio_batches_gt0,
	blocks >= 2 AND blocks < 16 AS multi_gran_window_2_to_15_pages
FROM pg_temp.aio_metrics(
	'SELECT count(*), sum(id), sum(entity_id), sum(amount), min(event_date), max(payload)
	 FROM sp_facts WHERE entity_id BETWEEN 10 AND 24 AND payload LIKE ''%a%''');

SELECT
	parity AS single_gran_parity,
	batches = 0 AS single_gran_point_no_overprefetch,
	blocks = 0 AS single_gran_point_zero_aio_blocks
FROM pg_temp.aio_metrics(
	'SELECT count(*), sum(id), sum(entity_id), sum(amount), min(event_date), max(payload)
	 FROM sp_facts WHERE entity_id = 10 AND payload LIKE ''%a%''');

DROP TABLE mp_tbl, sp_facts, sp_groups CASCADE;
RESET sift.agg_force;
RESET sift.test_limits;
RESET sift.backend_cache_kb;
RESET work_mem;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
