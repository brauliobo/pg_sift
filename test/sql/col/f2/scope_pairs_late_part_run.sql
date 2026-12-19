\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '32MB';
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

-- Members 1..320 in 4 base partitions, 8 scope keys of 40 members each (keys 1 and 2 in partition 1).
CREATE TABLE dim_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT m, ((m - 1) / 40) + 1
FROM generate_series(1, 320) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, metric, active)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT sift._test_f2_split_many('facts_base', 1, NULL, 3, 80) = 3 AS split_4_parts;

INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 320),
	date '2025-01-01' + ((i * 7) % 90),
	i % 4,
	100 + ((i * 19) % 500),
	(i % 11) <> 0
FROM generate_series(1, 12800) i;

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_init
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
-- Promote each of the 4 partitions' initial L1 part to L2 without merging the 4 partitions.
SELECT bool_and(c.done) AS promoted_l2
FROM sift._test_f2_partitions('facts_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_base', part.part_id, part.key_lo, g.ids) c \g /dev/null
ANALYZE facts, dim_pairs;

SELECT count(*) = 4 AS four_partitions
FROM sift._test_f2_partitions('facts_base');

CREATE FUNCTION pg_temp.check_key(label text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q_agg text;
	q_top_day text;
	q_top_metric text;
	ok_agg bool;
	ok_day bool;
	ok_metric bool;
	uses_scope bool;
BEGIN
	q_agg := format(
		'SELECT kind, count(*), sum(metric), min(metric), max(metric) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'GROUP BY kind', k);
	q_top_day := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'ORDER BY event_day DESC, id DESC LIMIT 12', k);
	q_top_metric := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = %s) '
		'ORDER BY metric DESC, id DESC LIMIT 12', k);
	ok_agg := pg_temp.derived_same(q_agg);
	ok_day := pg_temp.derived_same(q_top_day, true);
	ok_metric := pg_temp.derived_same(q_top_metric, true);
	uses_scope := pg_temp.derived_uses(pg_temp.derived_plan(q_agg), 'facts_scope');
	RETURN format('%s|k=%s|agg=%s|top_day=%s|top_metric=%s|scope=%s',
				  label, k, ok_agg, ok_day, ok_metric, uses_scope);
END $$;

CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
		  dims = 'kind', measures = 'metric', ring_cols = 'id, kind, metric',
		  topk = '12', refresh = 'manual')
	WHERE active;

-- Partition 1 gains a part after the build: the summary places its granules after those of partition 4.
INSERT INTO facts
SELECT 20000 + i, 1, date '2024-12-01' + (i % 28), i % 4, 200 + (i % 100), true
FROM generate_series(1, 320) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT pg_temp.check_key('late_part', 1);

-- Each pair edit refreshes keys 1 and 2 of partition 1 only.
UPDATE dim_pairs SET scope_key = 2 WHERE member_id = 2;
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT pg_temp.check_key('member_out', k) FROM generate_series(1, 2) k;

UPDATE dim_pairs SET scope_key = 1 WHERE member_id = 2;
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT pg_temp.check_key('member_back', k) FROM generate_series(1, 2) k;

UPDATE dim_pairs SET scope_key = 2 WHERE member_id = 3;
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT pg_temp.check_key('next_member_out', k) FROM generate_series(1, 2) k;
SELECT 'check_clean', NOT EXISTS (SELECT FROM sift.check('facts_scope', true));

DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
