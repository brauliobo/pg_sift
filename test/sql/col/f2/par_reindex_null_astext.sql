-- Regression test for parallel CREATE INDEX / REINDEX crash (double-pfree / AllocSet
-- freelist corruption in ent_month.c em_slot_to_cube) with 2 scopes, map float8 + list
-- struct paths, buckets, all-NULL astext leaf, and unsorted per-(entity, month) slot_dims.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE grp_map (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO grp_map SELECT e, 1 + (e % 3) FROM generate_series(1, 45) e;

CREATE TABLE org_map (
	entity_id int NOT NULL,
	org_id int NOT NULL,
	PRIMARY KEY (entity_id, org_id)
) WITH (autovacuum_enabled = false);
INSERT INTO org_map SELECT e, 1 + (e % 2) FROM generate_series(1, 45) e;

CREATE TABLE jpool (
	k int PRIMARY KEY,
	ratings jsonb NOT NULL,
	comments jsonb NOT NULL,
	sentiment jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO jpool
SELECT
	k,
	(SELECT jsonb_object_agg('r' || lpad(r::text, 2, '0'), ((k + r) % 10 + 1)::float8) FROM generate_series(1, 24) r),
	jsonb_build_array(jsonb_build_object('type', 't' || (k % 3), 'score', ((k % 10) + 1)::float8)),
	jsonb_build_object('lang', 'l_' || (k % 16), 'mapped', NULL)
FROM generate_series(0, 95) k;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	cat_a text NOT NULL,
	cat_b text NOT NULL,
	ratings jsonb NOT NULL,
	comments jsonb NOT NULL,
	sentiment jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 19,800 rows: 45 entities x 4 months = 180 slots (110 rows/slot > SIFT_ENT_MONTH_MIN_ROWS=64).
-- cat_a (9) x cat_b (11) produces 99 out-of-order rollup groups (> SDIM_SORTED_MAX=32) across
-- multi-entity granules, exercising unsorted slot_dims in em_spill() and sift_em_finish().
INSERT INTO facts
SELECT
	i,
	1 + ((i - 1) % 45),
	date '2024-01-01' + (((((i - 1) / 45) % 4)) || ' months')::interval + (((i - 1) % 27) || ' days')::interval,
	'a_' || ((((i - 1) / 180) * 5) % 9),
	'b_' || ((((i - 1) / 180) * 4) % 11),
	j.ratings,
	j.comments,
	j.sentiment
FROM generate_series(1, 19800) i
JOIN jpool j ON j.k = ((i - 1) / 180) % 96;

DROP TABLE jpool;
VACUUM (FREEZE, ANALYZE) facts, grp_map, org_map;

CREATE FUNCTION pg_temp.keys_md5(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT md5(string_agg(s || ':' || scope_key || ':' || rows || ':' || sums::text, '|' ORDER BY s, scope_key))
	FROM generate_series(0, 1) s, sift._test_f2_scope_keys(idx, s)
$$;

CREATE FUNCTION pg_temp.same_rows(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET maintenance_work_mem = '8MB';

-- 1. Parallel CREATE INDEX and REINDEX INDEX
CREATE INDEX facts_idx ON facts USING sift_col (
	id, entity_id, event_date, cat_a, cat_b, ratings, comments, sentiment
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'ratings.* float8, comments[]{type text, score float8}, sentiment.lang astext, sentiment.mapped astext',
	buckets = 'ratings.*: [6.0, 8.0]; comments[].score: [6.0, 8.0]',
	scope = 'group_id: entity_id -> grp_map(entity_id, group_id); org_id: entity_id -> org_map(entity_id, org_id)',
	track_changes = 'ctid'
);

REINDEX INDEX facts_idx;

SELECT pg_temp.keys_md5('facts_idx') AS reindex_keys \gset

-- 2. Non-fused parallel scope rebuild + serial rebuild must match digests and key aggregates.
SET maintenance_work_mem = '32MB';
SELECT sift._test_f2_scope_rebuild('facts_idx') >= 0 AS par_scope_rebuilt;
SELECT pg_temp.keys_md5('facts_idx') = :'reindex_keys' AS par_keys_match;
SELECT
	sift._test_f2_scope_digest('facts_idx', 0) AS pd0,
	sift._test_f2_scope_digest('facts_idx', 1) AS pd1 \gset

SET max_parallel_maintenance_workers = 0;
SELECT sift._test_f2_scope_rebuild('facts_idx') = 0 AS serial_scope_rebuilt;
SELECT
	pg_temp.keys_md5('facts_idx') = :'reindex_keys' AS serial_keys_match,
	sift._test_f2_scope_digest('facts_idx', 0) = :'pd0' AS par_ser_d0_match,
	sift._test_f2_scope_digest('facts_idx', 1) = :'pd1' AS par_ser_d1_match;

-- 3. Structural check and query parity across both scopes, buckets, rollup, and all-NULL astext leaf.
SELECT count(*) AS check_problems FROM sift.check('facts_idx', heapallindexed => true);

SELECT pg_temp.same_rows(
	'SELECT g.group_id, count(*), round(avg((f.ratings->>''r01'')::float8)::numeric, 6), '
	'count(*) FILTER (WHERE (f.ratings->>''r01'')::float8 >= 8.0) AS ge8, '
	'count(*) FILTER (WHERE f.sentiment->>''mapped'' IS NULL) AS null_mapped '
	'FROM facts f JOIN grp_map g ON g.entity_id = f.entity_id GROUP BY g.group_id'
) AS group_map_parity;

SELECT pg_temp.same_rows(
	'SELECT o.org_id, f.cat_a, f.cat_b, count(*), count(*) FILTER (WHERE f.sentiment->>''mapped'' IS NOT NULL) AS nonnull_mapped '
	'FROM facts f JOIN org_map o ON o.entity_id = f.entity_id '
	'WHERE f.event_date >= date ''2024-02-01'' AND f.event_date < date ''2024-03-01'' '
	'GROUP BY o.org_id, f.cat_a, f.cat_b'
) AS org_rollup_parity;

SELECT pg_temp.same_rows(
	'SELECT o.org_id, count(*), round(avg((c->>''score'')::float8)::numeric, 6), '
	'count(*) FILTER (WHERE (c->>''score'')::float8 >= 6.0) AS ge6 '
	'FROM facts f JOIN org_map o ON o.entity_id = f.entity_id, '
	'LATERAL jsonb_array_elements(f.comments) AS c GROUP BY o.org_id'
) AS list_buckets_parity;

RESET max_parallel_maintenance_workers;
RESET min_parallel_table_scan_size;
RESET parallel_setup_cost;
RESET maintenance_work_mem;
DROP INDEX facts_idx;
DROP TABLE facts, grp_map, org_map;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
