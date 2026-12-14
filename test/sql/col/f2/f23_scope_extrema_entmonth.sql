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

-- 4 time-ordered partitions (Jan..Apr 2025), 8 members spanning ALL 4 partitions, 2 scope keys.
-- Each (member_id, month) has 80 rows (>= SIFT_ENT_MONTH_MIN_ROWS=64), so SEC_SCOPE_ENTITY_MONTH is built.
CREATE TABLE dim_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT m, CASE WHEN m <= 4 THEN 1 ELSE 2 END
FROM generate_series(1, 8) m;

CREATE TABLE facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	score float8 NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_base ON facts
	USING sift_col (id, member_id, event_day, kind, metric, score, active)
	WITH (key_order = 'event_day, member_id', preagg = 'off', track_changes = 'ctid');

-- Split into 4 date partitions: < Feb 1, [Feb 1, Mar 1), [Mar 1, Apr 1), >= Apr 1.
SELECT sift._test_f2_split('facts_base', 1, NULL, (date '2025-02-01' - date '2000-01-01')::bigint) > 0 AS s1 \g /dev/null
SELECT sift._test_f2_split('facts_base', 2, (date '2025-02-01' - date '2000-01-01')::bigint, (date '2025-03-01' - date '2000-01-01')::bigint) > 0 AS s2 \g /dev/null
SELECT sift._test_f2_split('facts_base', 3, (date '2025-03-01' - date '2000-01-01')::bigint, (date '2025-04-01' - date '2000-01-01')::bigint) > 0 AS s3 \g /dev/null

-- Populate 8 members x 4 months x 80 rows = 2,560 rows.
-- Interior values: event_day in [2..25] of each month, metric in [100..499], score in [10.0..49.9].
INSERT INTO facts
SELECT
	(mo * 1000) + ((m - 1) * 80) + r AS id,
	m AS member_id,
	(date '2025-01-01' + ((mo - 1) * interval '1 month'))::date + (1 + (r % 24)) AS event_day,
	r % 4 AS kind,
	100 + ((r * 17 + m * 13 + mo * 7) % 400) AS metric,
	10.0 + ((r * 17 + m * 13 + mo * 7) % 400) / 10.0 AS score,
	true AS active
FROM generate_series(1, 4) mo
CROSS JOIN generate_series(1, 8) m
CROSS JOIN generate_series(1, 80) r;

-- Plant tied MIN and tied MAX rows in Partition 1 (Jan 2025) for member_id=1 (scope_key=1):
-- Two tied MIN rows (ids 90001, 90002): event_day='2025-01-01', metric=1, score=-10.5, kind=0.
-- Two tied MAX rows (ids 90003, 90004): event_day='2025-01-27', metric=9999, score=999.5, kind=1.
INSERT INTO facts VALUES
	(90001, 1, date '2025-01-01', 0, 1, -10.5, true),
	(90002, 1, date '2025-01-01', 0, 1, -10.5, true),
	(90003, 1, date '2025-01-27', 1, 9999, 999.5, true),
	(90004, 1, date '2025-01-27', 1, 9999, 999.5, true);

SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_init
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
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

CREATE FUNCTION pg_temp.check_all(label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q_glob text;
	q_dim text;
	q_em text;
	q_k2 text;
	ok_glob bool;
	ok_dim bool;
	ok_em bool;
	ok_k2 bool;
	uses_scope bool;
BEGIN
	q_glob := 'SELECT count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)';
	q_dim := 'SELECT kind, count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind';
	q_em := 'SELECT count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id = 1';
	q_k2 := 'SELECT count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 2)';
	ok_glob := pg_temp.derived_same(q_glob);
	ok_dim := pg_temp.derived_same(q_dim);
	ok_em := pg_temp.derived_same(q_em);
	ok_k2 := pg_temp.derived_same(q_k2);
	uses_scope := pg_temp.derived_uses(pg_temp.derived_plan(q_glob), 'facts_scope');
	RETURN format('%s|glob=%s|dim=%s|em=%s|k2=%s|scope=%s', label, ok_glob, ok_dim, ok_em, ok_k2, uses_scope);
END $$;

CREATE FUNCTION pg_temp.hot_sub_hits(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	m text[];
BEGIN
	IF current_setting('server_version_num')::int < 180000 THEN
		-- PG 17 has no extension EXPLAIN options (EXPLAIN (SIFT) is PG 18+);
		-- still execute the query to verify it succeeds cleanly.
		EXECUTE q;
		RETURN 0;
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, FORMAT JSON) ' || q INTO j;
	m := regexp_match(j::text, '"Hot Sub":\s*\{\s*"Hits":\s*([0-9]+)');
	RETURN COALESCE(m[1]::int, -1);
END $$;

-- Initial build
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT entity_month_packed_bytes FROM sift._test_f2_scope_pack_stats(true) \gset
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, event_day)
	WITH (base = 'facts_base', pairs = 'dim_pairs(member_id, scope_key)',
		  dims = 'kind', measures = 'metric, score', refresh = 'manual')
	WHERE active;

SELECT 'init',
	r.full_builds = 1 AS full_ok,
	p.entity_month_packed_bytes > 0 AS em_built,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_pack_stats(true) p;

SELECT pg_temp.check_all('init');

-- Capture partition 1 ID (hot partition) vs cold partitions (2, 3, 4)
SELECT part_id AS p1_id FROM sift._test_f2_partitions('facts_base') ORDER BY part_id LIMIT 1 \gset

-- ============================================================================
-- Phase 1: Delete ONE copy of tied MIN (90001) and ONE copy of tied MAX (90003)
-- Must stay incremental at query time (0 L1 rescans) AND on maintain (0 cold partitions, EM kept)
-- ============================================================================
DELETE FROM facts WHERE id IN (90001, 90003);

-- Deleting one of two tied MIN/MAX stays at L2 (no L1/L0 rescan: hot_sub hits < 100 vs ~228 on rescan)
SELECT
	pg_temp.hot_sub_hits(
		'SELECT count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1)'
	) AS tied_glob_hits,
	pg_temp.hot_sub_hits(
		'SELECT kind, count(*), min(metric), max(metric), min(score), max(score) '
		'FROM facts WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1) GROUP BY kind'
	) AS tied_dim_hits \gset

SELECT 'tied_del_dv_rescan',
	(:tied_glob_hits >= 0 AND :tied_glob_hits < 100) AS glob_zero_rescan,
	(:tied_dim_hits >= 0 AND :tied_dim_hits < 100) AS dim_zero_rescan;

SELECT pg_temp.check_all('tied_del_dv');

-- Add an interior row in partition 1, flush, compact partition 1 only, and maintain facts_scope
INSERT INTO facts VALUES (90005, 1, date '2025-01-10', 2, 250, 25.0, true);
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_p1
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL)
)
SELECT done FROM gens, sift._test_f2_compact('facts_base', :p1_id, NULL, gens.ids) \g /dev/null

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT entity_month_packed_bytes FROM sift._test_f2_scope_pack_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'tied_del_maintain',
	r.full_builds = 0 AS no_full,
	r.rebuilt_partitions <= 1 AS one_part_max,
	NOT EXISTS (
		SELECT 1 FROM jsonb_object_keys(r.decoded_rows_by_partition) k
		WHERE k <> (:p1_id)::text
	) AS cold_parts_untouched,
	p.entity_month_packed_bytes > 0 AS em_kept,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_pack_stats(true) p;

SELECT pg_temp.check_all('tied_del_maintain');

-- ============================================================================
-- Phase 2: Delete LAST remaining copy of MIN (90002) and LAST copy of MAX (90004)
-- Must recompute accurately (min(metric) >= 100, max(metric) <= 500)
-- and still keep cold partitions untouched & entity_month intact.
-- ============================================================================
DELETE FROM facts WHERE id IN (90002, 90004);

SELECT pg_temp.check_all('last_del_dv');

INSERT INTO facts VALUES (90006, 1, date '2025-01-12', 3, 260, 26.0, true);
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) AS flushed_p2
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH gens AS (
	SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_base', :p1_id, NULL)
)
SELECT done FROM gens, sift._test_f2_compact('facts_base', :p1_id, NULL, gens.ids) \g /dev/null

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \gset
SELECT entity_month_packed_bytes FROM sift._test_f2_scope_pack_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'last_del_maintain',
	r.full_builds = 0 AS no_full,
	r.rebuilt_partitions <= 1 AS one_part_max,
	NOT EXISTS (
		SELECT 1 FROM jsonb_object_keys(r.decoded_rows_by_partition) k
		WHERE k <> (:p1_id)::text
	) AS cold_parts_untouched,
	p.entity_month_packed_bytes > 0 AS em_kept,
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true)) AS check_clean
FROM sift._test_f2_scope_refresh_stats(true) r,
	 sift._test_f2_scope_pack_stats(true) p;

SELECT pg_temp.check_all('last_del_maintain');

SELECT 'final_extrema',
	min(metric) >= 100 AS min_advanced,
	max(metric) <= 500 AS max_dropped,
	min(score) >= 10.0 AS fmin_advanced,
	max(score) <= 50.0 AS fmax_dropped
FROM facts
WHERE active AND member_id IN (SELECT member_id FROM dim_pairs WHERE scope_key = 1);

DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
