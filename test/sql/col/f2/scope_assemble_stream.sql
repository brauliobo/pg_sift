-- Regression test for col/f2 scope assemble/emit streaming (SEC_SCOPE_L0_SLICE, SEC_SCOPE_ENT_ROUTE,
-- SEC_SCOPE_DICT, SEC_SCOPE_MONTHMAP), overflow guards, SIFT_SMETA_OFF64/DICT64, and PairMap huge/uint64 offsets.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;

-- 1. Clustered primary-key scope with text dimension + multi-key partial granules: exercises SEC_SCOPE_L0_SLICE,
--    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_DICT, and SEC_SCOPE_MONTHMAP under small scope_pool_inline spill threshold.
CREATE TABLE grp_map (
	item_id int NOT NULL,
	grp_id int NOT NULL,
	PRIMARY KEY (item_id, grp_id)
) WITH (autovacuum_enabled = false);

-- Mostly 1:1 (90%) so clustered_pp + SEC_SCOPE_ENT_ROUTE are enabled, with group boundaries inside granules so L0 slices are emitted.
INSERT INTO grp_map
SELECT m, 1 + (m - 1) / 20 FROM generate_series(1, 800) m
UNION
SELECT m, 1 + ((m - 1) / 20 + 1) % 40 FROM generate_series(1, 800) m WHERE m % 10 = 0;

CREATE TABLE events (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	event_date date NOT NULL,
	tag text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO events
SELECT
	i,
	1 + (i - 1) / 8,
	date '2022-01-01' + ((i % 18) || ' months')::interval + ((i % 27) || ' days')::interval,
	'tag_' || lpad(((i * 7) % 120)::text, 3, '0'),
	(i % 100) + 1
FROM generate_series(1, 6400) i;

CREATE TABLE events_heap (LIKE events INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO events_heap SELECT * FROM events;

SET sift.test_limits = 'f2_granule_rows=128,scope_pool_inline=1024';
SET maintenance_work_mem = '8MB';

CREATE INDEX events_s ON events USING sift_col (
	item_id, event_date, tag, val
) WITH (
	key_order = 'item_id, event_date',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)',
	track_changes = 'ctid'
);

SELECT
	nkeys = 40 AS has_40_groups,
	l0_slices > 0 AS has_l0_slices,
	clustered AS is_clustered
FROM sift.scope_stats('events_s');

SELECT
	(regexp_match(sift._test_f2_scope_info('events_s', 0), 'l0:([0-9]+)'))[1]::bigint > 1024 AS l0_spilled,
	(regexp_match(sift._test_f2_scope_info('events_s', 0), 'dict:([0-9]+)'))[1]::bigint > 0 AS has_dict,
	(regexp_match(sift._test_f2_scope_info('events_s', 0), 'route:([0-9]+)'))[1]::bigint > 0 AS has_route
;

SELECT count(*) AS problems_initial FROM sift.check('events_s', heapallindexed => true);

CREATE FUNCTION check_parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE d1 bigint; d2 bigint;
BEGIN
	SELECT count(*) INTO d1 FROM (
		(SELECT g.grp_id, e.tag, count(*), sum(e.val) FROM events e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id, e.tag
		 EXCEPT ALL
		 SELECT g.grp_id, e.tag, count(*), sum(e.val) FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id, e.tag)
		UNION ALL
		(SELECT g.grp_id, e.tag, count(*), sum(e.val) FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id, e.tag
		 EXCEPT ALL
		 SELECT g.grp_id, e.tag, count(*), sum(e.val) FROM events e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id, e.tag)
	) x;
	SELECT count(*) INTO d2 FROM sift._test_f2_scope_keys('events_s', 0, NULL) k
	FULL JOIN (
		SELECT g.grp_id AS scope_key, count(*) AS rows, sum(e.val)::float8 AS s
		FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id GROUP BY 1
	) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums[1] IS DISTINCT FROM b.s;
	RETURN d1 = 0 AND d2 = 0;
END $$;

SELECT check_parity() AS parity_after_build;

-- 2. Pair edits + new rows + deletes + VACUUM (refresh via assemble.c with route merge + dict + L0 pool spill).
INSERT INTO grp_map SELECT m, 41 FROM generate_series(1, 40) m ON CONFLICT DO NOTHING;
DELETE FROM grp_map WHERE item_id BETWEEN 50 AND 55 AND grp_id <> 41;
INSERT INTO events
SELECT 8000 + i, 1 + (i % 800), date '2023-07-01' + ((i % 20) || ' days')::interval, 'tag_new_' || (i % 20), (i % 50) + 1
FROM generate_series(1, 400) i;
DELETE FROM events WHERE id BETWEEN 100 AND 250;
DELETE FROM events_heap WHERE id BETWEEN 100 AND 250;
INSERT INTO events_heap SELECT * FROM events WHERE id > 8000;
VACUUM events;
SELECT sift.merge('events_s', force => true) >= 0 AS merged_replacements;
DO $$ BEGIN PERFORM sift._test_f2_scope_refresh('events_s', true); END $$;

SELECT nkeys = 41 AS refreshed_41_groups, dirty_keys = 0 AS clean_after_vacuum FROM sift.scope_stats('events_s');
SELECT check_parity() AS parity_after_refresh;
SELECT count(*) AS problems_after_refresh FROM sift.check('events_s', heapallindexed => true);

-- 3. Compaction refresh (VACUUM FULL) with route rebuild.
VACUUM FULL events;
SELECT check_parity() AS parity_after_compact;
SELECT count(*) AS problems_after_compact FROM sift.check('events_s', heapallindexed => true);

-- 4. Ceiling/streaming unit scenarios inside PostgreSQL backend (BufFile, PG_TRY/PG_CATCH, MemoryContextAllocHuge).
SELECT sift._test_scope_summary('ceilings', 42);

RESET sift.test_limits;
RESET maintenance_work_mem;
DROP FUNCTION check_parity();
DROP TABLE events, events_heap, grp_map;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
