-- Builds under maintenance_work_mem = 1MB (col/f2/build/stage_merge.c, col/f2/cube/evict.c, col/f2/scope/build.c): a multi-epoch index with a skewed scope
-- keeps its budget scaled to the setting, streams level-2 spills a frame at a time, and answers exactly what the heap does.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

-- Group 1 holds half of the items: one hot key with every day of three years, a hundred small keys beside it.
CREATE TABLE grp_map (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp_map SELECT m, CASE WHEN m <= 1500 THEN 1 ELSE 2 + m % 100 END FROM generate_series(1, 3000) m;

CREATE TABLE events (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	event_date date NOT NULL,
	m1 int NOT NULL,
	m2 float8 NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO events
SELECT i, 1 + (i * 7919) % 3000, date '2021-01-01' + (i * 31) % 1095, i % 97, (i % 89) * 0.25
FROM generate_series(1, 60000) i; -- 60k rows over 1095 days give the hot key more level-2 day cubes than a 1MB budget holds, so the build spills them
CREATE TABLE events_heap (LIKE events INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO events_heap SELECT * FROM events;
VACUUM (FREEZE, ANALYZE) events;

SET maintenance_work_mem = '1MB';
SELECT FROM sift._test_f2_scope_build_stats(true);
CREATE INDEX events_idx ON events USING sift_col (item_id, event_date, m1, m2) WITH (
	key_order = 'item_id, event_date',
	time_slice = 'month',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)'
);

SELECT (SELECT count(*) FROM sift.parts('events_idx')) >= 36 AS multi_epoch,
       peak_stage_bytes <= 2 * 1024 * 1024 AS stage_bounded
FROM sift._test_build_stats();
-- the build summarizes the parts as it writes them; the summary built again after them reads the parts under the same budget
SELECT (regexp_match(sift._test_f2_scope_info('events_idx', 0), 'fused=([0-9]+)'))[1]::int AS fused;
SELECT FROM sift._test_f2_scope_build_stats(true);
SELECT sift._test_f2_scope_rebuild('events_idx') IS NOT NULL AS rebuilt;
SELECT l2_spills > 0 AS l2_spilled,
       l2_spill_bytes > 0 AS spill_bytes,
       peak_live <= 2 * 1024 * 1024 AS scope_bounded
FROM sift._test_f2_scope_build_stats(true);
SELECT nkeys = 101 AS has_101_keys, dirty_keys = 0 AS clean FROM sift.scope_stats('events_idx');
SELECT sift.verify('events_idx', true);
SELECT count(*) AS problems FROM sift.check('events_idx', heapallindexed => true);

CREATE FUNCTION same_rows(a text, b text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM ((%s EXCEPT ALL %s) UNION ALL (%s EXCEPT ALL %s)) d', a, b, b, a) INTO n;
	RETURN n = 0;
END $$;

CREATE FUNCTION parity(q text) RETURNS boolean LANGUAGE sql AS $$
	SELECT same_rows(format(q, 'events'), format(q, 'events_heap'))
$$;

SELECT parity('SELECT g.grp_id, count(*), sum(e.m1), sum(e.m2) FROM %s e JOIN grp_map g USING (item_id) GROUP BY g.grp_id') AS by_group,
       parity('SELECT count(*), sum(e.m1), sum(e.m2) FROM %s e JOIN grp_map g USING (item_id) WHERE g.grp_id = 1') AS hot_key,
       parity('SELECT g.grp_id, date_trunc(''month'', e.event_date), count(*), sum(e.m1) FROM %s e JOIN grp_map g USING (item_id) '
              'WHERE g.grp_id IN (1, 7) GROUP BY 1, 2') AS by_month,
       parity('SELECT count(*), sum(e.m2) FROM %s e JOIN grp_map g USING (item_id) '
              'WHERE g.grp_id = 1 AND e.event_date BETWEEN date ''2022-02-03'' AND date ''2022-02-17''') AS day_window;

DROP TABLE events, events_heap, grp_map;
DROP FUNCTION parity(text);
DROP FUNCTION same_rows(text, text);
RESET maintenance_work_mem;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
