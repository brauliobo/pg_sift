-- Format 2 summaries written with the parts, decided scope by scope. A scope the first phase cannot decide (a text member: its pairs are coded by the key map) is
-- built after the parts alone, while the other scopes of the index keep the summaries their participants wrote; a build that slices the parts by time (one part per
-- epoch of a partition) summarizes them with the parts too, the ring of time breaking ties by the order of the manifest. Each summary reads as the join over the heap
-- and as one built after the parts (sift._test_f2_scope_digest, the newest rows of every key).
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 30 FROM generate_series(1, 3000) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING;
CREATE TABLE sku_tags (sku text NOT NULL, tag_id int NOT NULL, PRIMARY KEY (sku, tag_id)) WITH (autovacuum_enabled = false);
INSERT INTO sku_tags SELECT 'sku-' || s, 1 + (s * 7 + j) % 12 FROM generate_series(0, 199) s, generate_series(0, 1) j ON CONFLICT DO NOTHING;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, sku text NOT NULL, event_date timestamptz NOT NULL, metric int NOT NULL)
	WITH (autovacuum_enabled = false, parallel_workers = 2);
-- 200000 rows: past three quarters of a 4 MB maintenance_work_mem, the build stages them in key ranges and writes several parts
INSERT INTO facts SELECT i, 1 + (i::int8 * 7919 % 3000)::int, 'sku-' || (i % 200), timestamptz '2025-01-01' + i * interval '2 minutes', i % 1000 FROM generate_series(1, 200000) i;
VACUUM ANALYZE facts, entity_groups, sku_tags;

CREATE FUNCTION info(idx regclass, what text) RETURNS bigint LANGUAGE sql AS
$$ SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint $$;
CREATE FUNCTION group_diff(idx regclass) RETURNS bigint LANGUAGE sql AS
$$ SELECT count(*) FROM sift._test_f2_scope_keys(idx, 0) k
	FULL JOIN (SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.metric)]::float8[] AS sums
			   FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1) b USING (scope_key)
	WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums $$;
CREATE FUNCTION newest(idx regclass, ord int) RETURNS text LANGUAGE sql AS
$$ SELECT md5(string_agg(k || ':' || sift._test_f2_scope_latest(idx, ord, k, 64)::text, ',' ORDER BY k)) FROM generate_series(1, 30) k $$;
CREATE FUNCTION summaries(idx regclass) RETURNS text LANGUAGE sql AS
$$ SELECT sift._test_f2_scope_digest(idx, 0) || '/' || newest(idx, 0) $$;
-- the answer of the summaries against the heap: the same query over a materialized copy no index reads
CREATE FUNCTION by_group_same(g int[]) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.agg_force = on;
	RETURN sift_helpers.same_rows(
		format('SELECT g.group_id, count(*), sum(f.metric), max(f.event_date) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY (%L) GROUP BY 1', g),
		format('WITH f AS MATERIALIZED (SELECT * FROM facts) SELECT g.group_id, count(*), sum(f.metric), max(f.event_date) FROM f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY (%L) GROUP BY 1', g));
END $$;

-- 1. Two scopes, the second over a text member: the first is summarized with the parts, the second alone after them (its granules read once)
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
\set fused0 0
\set declined0 0
\set reread0 0
CREATE INDEX facts_two ON facts USING sift_col (id, entity_id, sku, event_date, metric) WITH (key_order = 'entity_id, id',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); tag_id: sku -> sku_tags(sku, tag_id)');
SELECT info('facts_two', 'parts') >= 2 AS several_parts, info('facts_two', 'fused') - :fused0 AS fused, info('facts_two', 'declined') - :declined0 AS declined,
	info('facts_two', 'reread_granules') - :reread0 = info('facts_two', 'granules') AS one_scope_read,
	group_diff('facts_two') AS group_differences, (SELECT count(*) FROM sift.check('facts_two')) AS problems;
SELECT summaries('facts_two') AS fused_summary \gset
SELECT by_group_same('{4,19}') AS groups_like_heap;
SELECT sift._test_f2_scope_rebuild('facts_two') IS NOT NULL AS rebuilt;
SELECT summaries('facts_two') = :'fused_summary' AS rebuilt_like_fused;
SELECT info('facts_two', 'fused') AS fused0 \gset
DROP INDEX facts_two;

-- 2. The same index by the participants of a parallel build: their parts, summarized as a rebuild by them does
SET max_parallel_maintenance_workers = 2;
CREATE INDEX facts_two_p ON facts USING sift_col (id, entity_id, sku, event_date, metric) WITH (key_order = 'entity_id, id',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id); tag_id: sku -> sku_tags(sku, tag_id)');
SELECT (SELECT workers_launched > 0 FROM sift._test_build_stats()) AS build_workers, info('facts_two_p', 'fused') - :fused0 AS fused,
	group_diff('facts_two_p') AS group_differences, (SELECT count(*) FROM sift.check('facts_two_p')) AS problems;
SELECT summaries('facts_two_p') AS fused_summary \gset
SELECT sift._test_f2_scope_rebuild('facts_two_p') IS NOT NULL AS rebuilt;
SELECT summaries('facts_two_p') = :'fused_summary' AS rebuilt_like_fused;
SELECT info('facts_two_p', 'fused') AS fused0, info('facts_two_p', 'reread_granules') AS reread0 \gset
DROP INDEX facts_two_p;

-- 3. Parts sliced by month: several parts a partition, summarized as they are written, alone and in parallel
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_ep ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', time_slice = 'month',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
SELECT (SELECT count(*) FROM sift.parts('facts_ep')) > partitions AS epoch_parts, info('facts_ep', 'fused') - :fused0 AS fused,
	info('facts_ep', 'reread_granules') = :reread0 AS no_reread, group_diff('facts_ep') AS group_differences, (SELECT count(*) FROM sift.check('facts_ep')) AS problems
FROM sift._test_build_stats();
SELECT newest('facts_ep', 0) AS epoch_newest \gset
SELECT by_group_same('{1,7,30}') AS groups_like_heap;
-- built after the parts, the zones of id rise from part to part and give it a ring of its own; the first phase sees no zones and keeps the ring of time alone
SELECT info('facts_ep', 'rings') AS fused_rings, sift._test_f2_scope_rebuild('facts_ep') IS NOT NULL AS rebuilt, info('facts_ep', 'rings') AS rebuilt_rings;
SELECT newest('facts_ep', 0) = :'epoch_newest' AS rebuilt_time_ring_like_fused, group_diff('facts_ep') AS group_differences;
SELECT info('facts_ep', 'fused') AS fused0 \gset
DROP INDEX facts_ep;
SET max_parallel_maintenance_workers = 2;
CREATE INDEX facts_ep_p ON facts USING sift_col (id, entity_id, event_date, metric) WITH (key_order = 'entity_id, id', time_slice = 'month',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
SELECT (SELECT workers_launched > 0 FROM sift._test_build_stats()) AS build_workers, info('facts_ep_p', 'fused') - :fused0 AS fused,
	group_diff('facts_ep_p') AS group_differences, (SELECT count(*) FROM sift.check('facts_ep_p')) AS problems;
SELECT newest('facts_ep_p', 0) AS epoch_newest \gset
SELECT sift._test_f2_scope_rebuild('facts_ep_p') IS NOT NULL AS rebuilt;
SELECT newest('facts_ep_p', 0) = :'epoch_newest' AS rebuilt_time_ring_like_fused, group_diff('facts_ep_p') AS group_differences;
DROP INDEX facts_ep_p;

DROP TABLE facts, entity_groups, sku_tags;
DROP FUNCTION info(regclass, text), group_diff(regclass), newest(regclass, int), summaries(regclass), by_group_same(int[]);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
