-- Regression test for scope build eviction and BufFile pool spill (col/f2/cube/{build,evict,pool,assemble}.c):
--   1. Large base state (200 groups x 62 months x 16 measures) with constrained maintenance_work_mem must not
--      collapse L1 nodes to nrefs = 1 or thrash per-granule L2 spills.
--   2. l0pool and l1pool spill cleanly to BufFile past scope_pool_inline during plain build, CONCURRENTLY build,
--      and refresh (assemble.c), with exact query parity vs heap join and clean sift.check().
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;

CREATE TABLE grp_map (
	item_id int NOT NULL,
	grp_id int NOT NULL,
	PRIMARY KEY (item_id, grp_id)
) WITH (autovacuum_enabled = false);

-- 2000 items scattered across 200 groups; even items also share a group per 32-item window so L0 slices are emitted.
INSERT INTO grp_map
SELECT m, 1 + (m * 37) % 200 FROM generate_series(1, 2000) m
UNION
SELECT m, 1 + ((m / 32) * 7) % 200 FROM generate_series(1, 2000) m WHERE m % 2 = 0;

CREATE TABLE events (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	event_date date NOT NULL,
	m01 int NOT NULL,
	m02 int NOT NULL,
	m03 int NOT NULL,
	m04 int NOT NULL,
	m05 int NOT NULL,
	m06 int NOT NULL,
	m07 int NOT NULL,
	m08 int NOT NULL,
	m09 float8 NOT NULL,
	m10 float8 NOT NULL,
	m11 float8 NOT NULL,
	m12 float8 NOT NULL,
	m13 float8 NOT NULL,
	m14 float8 NOT NULL,
	m15 float8 NOT NULL,
	m16 float8 NOT NULL
) WITH (autovacuum_enabled = false);

-- 8000 rows (4 rows per item_id, across 62 calendar months and 16 measures; ~63 granules at 128 rows/granule).
INSERT INTO events
SELECT
	i,
	1 + (i - 1) / 4,
	date '2020-01-01' + ((((i - 1) / 128 + (i % 3)) % 62) || ' months')::interval + ((i % 28) || ' days')::interval,
	(i % 101) + 1, (i % 97) + 2, (i % 89) + 3, (i % 83) + 4,
	(i % 79) + 5, (i % 73) + 6, (i % 71) + 7, (i % 67) + 8,
	((i % 61) + 1) * 0.5, ((i % 59) + 1) * 0.25, ((i % 53) + 1) * 0.125, ((i % 47) + 1) * 0.5,
	((i % 43) + 1) * 0.25, ((i % 41) + 1) * 0.125, ((i % 37) + 1) * 0.5, ((i % 31) + 1) * 0.25
FROM generate_series(1, 8000) i;

CREATE TABLE events_heap (LIKE events INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO events_heap SELECT * FROM events;

SET sift.test_limits = 'f2_granule_rows=128,scope_build_mem_min=65536,scope_pool_inline=16384';

-- 1. Plain CREATE INDEX under constrained maintenance_work_mem (4MB) with BufFile pool spill.
SET maintenance_work_mem = '4MB';
CREATE INDEX events_s ON events USING sift_col (
	item_id, event_date,
	m01, m02, m03, m04, m05, m06, m07, m08,
	m09, m10, m11, m12, m13, m14, m15, m16
) WITH (
	key_order = 'item_id, event_date',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)',
	track_changes = 'ctid'
);

SELECT
	nkeys = 200 AS has_200_groups,
	l0_slices > 50 AS has_l0_slices,
	l1_nodes BETWEEN 200 AND 1000 AS l1_nodes_batched,
	bytes > 16384 AS summary_past_inline
FROM sift.scope_stats('events_s');

SELECT count(*) AS problems_s FROM sift.check('events_s', heapallindexed => true);
DROP INDEX events_s;

-- 2. CREATE INDEX CONCURRENTLY (validation -> scope_validated -> sift_f2_scope_build) with BufFile pool spill.
SET maintenance_work_mem = '8MB';
CREATE INDEX CONCURRENTLY events_c ON events USING sift_col (
	item_id, event_date,
	m01, m02, m03, m04, m05, m06, m07, m08,
	m09, m10, m11, m12, m13, m14, m15, m16
) WITH (
	key_order = 'item_id, event_date',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)',
	track_changes = 'ctid'
);

SELECT
	nkeys = 200 AS has_200_groups,
	l0_slices > 50 AS has_l0_slices,
	l1_nodes BETWEEN 200 AND 600 AS l1_nodes_batched,
	bytes > 16384 AS summary_past_inline
FROM sift.scope_stats('events_c');

SELECT
	(regexp_match(sift._test_f2_scope_info('events_c', 0), 'sections=l0:([0-9]+) l1:([0-9]+)'))[1]::bigint > 16384 AS l0_spilled_to_buffile,
	(regexp_match(sift._test_f2_scope_info('events_c', 0), 'sections=l0:([0-9]+) l1:([0-9]+)'))[2]::bigint > 16384 AS l1_spilled_to_buffile;

-- 3. Parity checks against heap join across GROUP BY grp_id, point key, and monthly queries.
CREATE FUNCTION same_rows(a text, b text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM ((%s EXCEPT ALL %s) UNION ALL (%s EXCEPT ALL %s)) d', a, b, b, a) INTO n;
	RETURN n = 0;
END $$;

CREATE FUNCTION check_parity(tbl text) RETURNS boolean LANGUAGE sql AS $$
	SELECT
		same_rows(
			format('SELECT g.grp_id, count(*), sum(e.m01), sum(e.m08), sum(e.m09), sum(e.m16) FROM %s e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id', tbl),
			'SELECT g.grp_id, count(*), sum(e.m01), sum(e.m08), sum(e.m09), sum(e.m16) FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id GROUP BY g.grp_id'
		)
		AND same_rows(
			format('SELECT count(*), sum(e.m01), sum(e.m08), sum(e.m12), sum(e.m16) FROM %s e JOIN grp_map g ON g.item_id = e.item_id WHERE g.grp_id = 42', tbl),
			'SELECT count(*), sum(e.m01), sum(e.m08), sum(e.m12), sum(e.m16) FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id WHERE g.grp_id = 42'
		)
		AND same_rows(
			format('SELECT g.grp_id, count(*), sum(e.m03), sum(e.m11) FROM %s e JOIN grp_map g ON g.item_id = e.item_id WHERE e.event_date >= date ''2020-03-01'' AND e.event_date < date ''2020-04-01'' GROUP BY g.grp_id', tbl),
			'SELECT g.grp_id, count(*), sum(e.m03), sum(e.m11) FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id WHERE e.event_date >= date ''2020-03-01'' AND e.event_date < date ''2020-04-01'' GROUP BY g.grp_id'
		)
$$;

SELECT check_parity('events') AS parity_after_build;

-- 4. Exercise scope refresh (assemble.c BufFile L0 pool spill) after pair edits + VACUUM.
INSERT INTO grp_map SELECT m, 201 FROM generate_series(1, 30) m ON CONFLICT DO NOTHING;
DELETE FROM grp_map WHERE item_id BETWEEN 100 AND 130 AND grp_id <> 201;
VACUUM events;

SELECT sift._test_f2_scope_refresh('events_c', true) = 1 AS refreshed_pair_edits;
SELECT nkeys = 201 AS refreshed_keys, dirty_keys = 0 AS clean_after_vacuum FROM sift.scope_stats('events_c');
SELECT check_parity('events') AS parity_after_refresh;

-- 5. Exact cube parity via test helper + full index verification.
SELECT count(*) AS cube_diffs
FROM sift._test_f2_scope_keys('events_c', 0, NULL) k
FULL JOIN (
	SELECT g.grp_id AS scope_key, count(*) AS rows, sum(e.m01)::float8 AS s1, sum(e.m16)::float8 AS s16
	FROM events_heap e JOIN grp_map g ON g.item_id = e.item_id
	GROUP BY 1
) b USING (scope_key)
WHERE k.rows IS DISTINCT FROM b.rows OR k.sums[1] IS DISTINCT FROM b.s1 OR k.sums[16] IS DISTINCT FROM b.s16;

SELECT count(*) AS problems_c FROM sift.check('events_c', heapallindexed => true);

RESET sift.test_limits;
RESET maintenance_work_mem;
DROP FUNCTION check_parity(text), same_rows(text, text);
DROP TABLE events, events_heap, grp_map;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
