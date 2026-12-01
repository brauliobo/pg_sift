-- Regression tests for Wave 1.1 scope overlay cache and need-mask pruning:
-- 1) Cache hit on ranged exclusions + MVCC / manifest / txn invalidation;
-- 2) SiftScopeNeedMask pruning parity on count(*), single-measure, and map-measure queries (plus need_covers hit vs miss);
-- 3) L0 slab event_date span pruning + inverted small-DV scan parity (with and without excl_leaf).
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=256';
SET TimeZone = 'UTC';

CREATE TABLE ocn_parents (
	entity_id int NOT NULL,
	parent_id int NOT NULL,
	PRIMARY KEY (entity_id, parent_id)
) WITH (autovacuum_enabled = false);
INSERT INTO ocn_parents SELECT e, 1 + e % 5 FROM generate_series(1, 200) e;
INSERT INTO ocn_parents SELECT e, 1 + (e + 2) % 5 FROM generate_series(1, 200, 10) e;

CREATE TABLE ocn_events (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date,
	deleted_at timestamp,
	amount numeric(12,2),
	qty int,
	score float8,
	is_vip bool NOT NULL,
	meta jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ocn_events
SELECT i,
	1 + (i * 7919) % 200,
	CASE WHEN i % 199 = 0 THEN NULL ELSE DATE '2025-01-01' + (i % 180) END,
	CASE WHEN i % 29 = 0 THEN TIMESTAMP '2025-07-01 00:00:00' ELSE NULL END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE ((i % 500) - 100) / 4.0 END,
	CASE WHEN i % 17 = 0 THEN NULL ELSE i % 31 END,
	CASE WHEN i % 19 = 0 THEN NULL ELSE ((i % 70) - 20) * 0.25 END,
	(i % 4 = 0),
	jsonb_build_object('k1', (i % 23 - 5) + 0.5, 'k2', (i % 11) + 0.25)
FROM generate_series(1, 4000) i;

CREATE INDEX ocn_events_ix ON ocn_events
	USING sift_col (id, entity_id, event_date, deleted_at, amount, qty, score, is_vip, meta)
	WITH (
		key_order = 'event_date, entity_id',
		paths = 'meta.* float8',
		scope = 'parent_id: entity_id -> ocn_parents(entity_id, parent_id)',
		track_changes = 'ctid'
	);
VACUUM (ANALYZE) ocn_events;
ANALYZE ocn_parents;

CREATE FUNCTION ocn_check(label text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	l text;
	plan text := '';
	a text;
	b text;
	src text := 'other';
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan := plan || l;
	END LOOP;
	IF plan LIKE '%Scope Source: Stored summary%' THEN
		src := 'summary';
	ELSIF plan LIKE '%Scope Source: Join%' THEN
		src := 'join';
	END IF;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'') FROM (' || q || ') r' INTO b;
	RETURN label || ': same=' || (a IS NOT DISTINCT FROM b)::text || ' src=' || src;
END $$;

-- Part 1: Ranged exclusions cache populate, hit, sub-range hit, wider range, uncommitted vs committed MVCC invalidation
DELETE FROM ocn_events WHERE id IN (5, 105, 505, 1005, 2505);

\set q_feb_mar 'SELECT count(*), sum(e.amount), avg(e.score) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-02-01'' AND e.event_date < DATE ''2025-04-01'''
\set q_mar     'SELECT count(*), sum(e.amount), avg(e.score) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-03-01'' AND e.event_date < DATE ''2025-04-01'''
\set q_jan_mar 'SELECT count(*), sum(e.amount), avg(e.score) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-01-01'' AND e.event_date < DATE ''2025-04-01'''
\set q_monthly 'SELECT p.parent_id, date_trunc(''month'', e.event_date), count(*), sum(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id IN (1, 2) AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-02-01'' AND e.event_date < DATE ''2025-05-01'' GROUP BY 1, 2'

SELECT ocn_check('ranged_excl_populate', :'q_feb_mar');
SELECT ocn_check('ranged_excl_cache_hit', :'q_feb_mar');
SELECT ocn_check('ranged_excl_subrange_hit', :'q_mar');
SELECT ocn_check('ranged_excl_wider_range', :'q_jan_mar');
SELECT ocn_check('ranged_excl_monthly_1', :'q_monthly');
SELECT ocn_check('ranged_excl_monthly_2', :'q_monthly');

-- Uncommitted delete must not poison cache; rollback restores exact cached state
BEGIN;
DELETE FROM ocn_events WHERE id = 205;
SELECT ocn_check('ranged_excl_uncommitted', :'q_feb_mar');
ROLLBACK;
SELECT ocn_check('ranged_excl_after_rollback', :'q_feb_mar');

-- Committed delete and exclusion update must invalidate cache via MVCC snapshot / manifest version
DELETE FROM ocn_events WHERE id = 305;
SELECT ocn_check('ranged_excl_after_commit_del', :'q_feb_mar');
UPDATE ocn_events SET deleted_at = TIMESTAMP '2025-06-01 00:00:00' WHERE id = 405;
SELECT ocn_check('ranged_excl_after_commit_upd', :'q_feb_mar');

-- Part 2: L0 slab inserts across months + SiftScopeNeedMask pruning + need_covers hit/miss
INSERT INTO ocn_events VALUES
	(4001, 1, DATE '2025-01-10', NULL, 12.50, 3, 1.5, true, '{"k1": 2.5, "k2": 1.25}'),
	(4002, 1, DATE '2025-03-10', NULL, 25.00, 7, 2.5, false, '{"k1": 4.5, "k2": 2.25}'),
	(4003, 1, DATE '2025-03-15', TIMESTAMP '2025-03-16 00:00:00', 99.00, 9, 9.5, true, '{"k1": 9.5, "k2": 9.25}'),
	(4004, 1, DATE '2025-06-10', NULL, NULL, 5, NULL, true, '{"k1": 1.5, "k2": 0.25}'),
	(4005, 1, NULL, NULL, 7.00, 1, 0.5, false, '{"k1": 0.5, "k2": 0.25}');

-- Pair edit + L0 slab + DVs together exercise all overlay decode paths under SiftScopeNeedMask
DELETE FROM ocn_parents WHERE entity_id = 11 AND parent_id = 2;

SELECT ocn_check('need_count_star_all',
	'SELECT count(*) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');
SELECT ocn_check('need_single_amount',
	'SELECT sum(e.amount) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');
SELECT ocn_check('need_qty_minmax',
	'SELECT count(*), min(e.qty), max(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');
SELECT ocn_check('need_score_and_map',
	'SELECT count(*), sum(e.score), sum((e.meta->>''k1'')::float8) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');
-- Narrower need after wider cached slot (need_covers hit), then count(*)
SELECT ocn_check('need_narrower_hit',
	'SELECT sum(e.score) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');
SELECT ocn_check('need_count_star_hit',
	'SELECT count(*) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL');

-- L0 slab span pruning: narrow March window and empty future window
SELECT ocn_check('slab_prune_march',
	'SELECT count(*), sum(e.amount), sum((e.meta->>''k1'')::float8) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-03-01'' AND e.event_date < DATE ''2025-04-01''');
SELECT ocn_check('slab_prune_empty',
	'SELECT count(*), sum(e.amount) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 1 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2026-01-01'' AND e.event_date < DATE ''2026-02-01''');

-- Part 3: Flush L0 slab and test inverted small-DV scan in gone_granules (both excl_leaf < 0 and excl_leaf >= 0)
VACUUM ocn_events;
DELETE FROM ocn_events WHERE id IN (17, 2503);

SELECT ocn_check('small_dv_no_excl_1',
	'SELECT count(*), sum(e.amount), sum(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 2');
SELECT ocn_check('small_dv_no_excl_2',
	'SELECT count(*), sum(e.amount), sum(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 2');
SELECT ocn_check('small_dv_with_excl_1',
	'SELECT count(*), sum(e.amount), sum(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 2 AND e.deleted_at IS NULL');
SELECT ocn_check('small_dv_with_excl_2',
	'SELECT count(*), sum(e.amount), sum(e.qty) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 2 AND e.deleted_at IS NULL');
SELECT ocn_check('small_dv_ranged_excl',
	'SELECT count(*), sum(e.amount) FROM ocn_events e JOIN ocn_parents p ON p.entity_id = e.entity_id WHERE p.parent_id = 2 AND e.deleted_at IS NULL AND e.event_date >= DATE ''2025-02-01'' AND e.event_date < DATE ''2025-04-01''');

DROP FUNCTION ocn_check(text, text);
DROP TABLE ocn_events, ocn_parents;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
RESET sift.test_limits;
RESET sift.agg_force;
RESET TimeZone;
