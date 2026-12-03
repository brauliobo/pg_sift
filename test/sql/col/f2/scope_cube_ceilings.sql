-- Regression test for col/f2 scope & cube ceilings: temp_file_limit=0 eviction, dual-excl lazy heap alloc,
-- SEC_SCOPE_DICT outside hot_hdr with non-bool dims/rollups, streaming 64-bit emit, and k-way entity_month merge.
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

INSERT INTO grp_map
SELECT m, 1 + (m - 1) / 2 FROM generate_series(1, 40) m
UNION
SELECT m, 1 + ((m - 1) / 2 + 1) % 20 FROM generate_series(1, 40) m WHERE m % 4 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	event_ts timestamptz NOT NULL,
	removed_at timestamptz,
	kind text NOT NULL,
	code text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);

-- 25,600 rows over 40 entities x 3 months (>= 64 rows per (entity, month, is_excl) entry so SIFT_SMETA_ENTITY_MONTH stays active)
INSERT INTO facts
SELECT
	i,
	1 + (i - 1) % 40,
	timestamptz '2024-01-01 00:00:00+00' + ((i % 3) || ' months')::interval + ((i % 25) || ' days')::interval,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-01-01 00:00:00+00' ELSE NULL END,
	'kind_' || lpad((i % 24)::text, 2, '0'),
	'code_' || lpad((i % 60)::text, 3, '0'),
	(i % 90) + 1
FROM generate_series(1, 25600) i;

CREATE TABLE facts_heap (LIKE facts INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO facts_heap SELECT * FROM facts;

-- 1. Build under temp_file_limit = 0 with tight maintenance_work_mem (H2 evict.c + ent_month.c guard,
--    lazy excl, SEC_SCOPE_DICT outside hot_hdr, non-bool dims + rollups).
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '4MB';
SET max_parallel_maintenance_workers = 0;
SET temp_file_limit = 0;

CREATE INDEX facts_s ON facts USING sift_col (
	item_id, event_ts, removed_at, kind, code, val
) WITH (
	key_order = 'item_id, event_ts',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)',
	track_changes = 'ctid'
);

RESET temp_file_limit;

SELECT count(*) AS problems_tfl0 FROM sift.check('facts_s', heapallindexed => true);
SELECT
	nkeys = 20 AS has_20_groups,
	(regexp_match(sift._test_f2_scope_info('facts_s', 0), 'dict:([0-9]+)'))[1]::bigint > 0 AS has_dict,
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 16384) <> 0 AS has_dual_excl,
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 32768) <> 0 AS has_entity_month
FROM sift.scope_stats('facts_s');

CREATE FUNCTION check_facts_parity() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE d1 bigint; d2 bigint; d3 bigint;
BEGIN
	-- Live + excluded all-time + dim group parity
	SELECT count(*) INTO d1 FROM (
		(SELECT g.grp_id, f.kind, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id WHERE f.removed_at IS NULL GROUP BY 1, 2
		 EXCEPT ALL
		 SELECT g.grp_id, f.kind, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id WHERE f.removed_at IS NULL GROUP BY 1, 2)
		UNION ALL
		(SELECT g.grp_id, f.kind, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id WHERE f.removed_at IS NULL GROUP BY 1, 2
		 EXCEPT ALL
		 SELECT g.grp_id, f.kind, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id WHERE f.removed_at IS NULL GROUP BY 1, 2)
	) x;
	-- Unfiltered (live + excluded) single-year + day-range parity
	SELECT count(*) INTO d2 FROM (
		(SELECT g.grp_id, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.event_ts >= timestamptz '2024-01-01 00:00:00+00' AND f.event_ts < timestamptz '2025-01-01 00:00:00+00' GROUP BY 1
		 EXCEPT ALL
		 SELECT g.grp_id, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.event_ts >= timestamptz '2024-01-01 00:00:00+00' AND f.event_ts < timestamptz '2025-01-01 00:00:00+00' GROUP BY 1)
		UNION ALL
		(SELECT g.grp_id, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.event_ts >= timestamptz '2024-01-01 00:00:00+00' AND f.event_ts < timestamptz '2025-01-01 00:00:00+00' GROUP BY 1
		 EXCEPT ALL
		 SELECT g.grp_id, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.event_ts >= timestamptz '2024-01-01 00:00:00+00' AND f.event_ts < timestamptz '2025-01-01 00:00:00+00' GROUP BY 1)
	) x;
	-- Day-window filtered parity
	SELECT count(*) INTO d3 FROM (
		(SELECT g.grp_id, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.removed_at IS NULL AND f.event_ts >= timestamptz '2024-03-05 00:00:00+00' AND f.event_ts < timestamptz '2024-03-20 00:00:00+00' GROUP BY 1
		 EXCEPT ALL
		 SELECT g.grp_id, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.removed_at IS NULL AND f.event_ts >= timestamptz '2024-03-05 00:00:00+00' AND f.event_ts < timestamptz '2024-03-20 00:00:00+00' GROUP BY 1)
		UNION ALL
		(SELECT g.grp_id, count(*), sum(f.val) FROM facts_heap f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.removed_at IS NULL AND f.event_ts >= timestamptz '2024-03-05 00:00:00+00' AND f.event_ts < timestamptz '2024-03-20 00:00:00+00' GROUP BY 1
		 EXCEPT ALL
		 SELECT g.grp_id, count(*), sum(f.val) FROM facts f JOIN grp_map g ON g.item_id = f.item_id
		 WHERE f.removed_at IS NULL AND f.event_ts >= timestamptz '2024-03-05 00:00:00+00' AND f.event_ts < timestamptz '2024-03-20 00:00:00+00' GROUP BY 1)
	) x;
	RETURN d1 = 0 AND d2 = 0 AND d3 = 0;
END $$;

SELECT check_facts_parity() AS parity_after_tfl0_build;

-- 2. Refresh (VACUUM) with new dict entries, pair edits, excluded rows, and entity_month merge.
INSERT INTO grp_map SELECT m, 21 FROM generate_series(1, 3) m ON CONFLICT DO NOTHING;
DELETE FROM grp_map WHERE item_id BETWEEN 39 AND 40 AND grp_id <> 21;
INSERT INTO facts
SELECT
	30000 + i,
	1 + (i % 40),
	timestamptz '2024-03-01 00:00:00+00' + ((i % 20) || ' days')::interval,
	CASE WHEN i % 15 = 0 THEN timestamptz '2025-03-01 00:00:00+00' ELSE NULL END,
	'kind_new_' || (i % 10),
	'code_new_' || (i % 25),
	(i % 40) + 1
FROM generate_series(1, 300) i;
INSERT INTO facts_heap SELECT * FROM facts WHERE id > 30000;
DELETE FROM facts WHERE id BETWEEN 50 AND 120;
DELETE FROM facts_heap WHERE id BETWEEN 50 AND 120;
VACUUM facts;

SELECT check_facts_parity() AS parity_after_refresh;
SELECT
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 16384) <> 0 AS has_dual_excl_after_refresh,
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 32768) <> 0 AS has_entity_month_after_refresh;
SELECT count(*) AS problems_after_refresh FROM sift.check('facts_s', heapallindexed => true);

-- 3. Multi-part parallel/fused build (H8 build_fused.c + T3-11 k-way entity_month merge).
DROP INDEX facts_s;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '8MB';
CREATE INDEX facts_s ON facts USING sift_col (
	item_id, event_ts, removed_at, kind, code, val
) WITH (
	key_order = 'item_id, event_ts',
	scope = 'grp_id: item_id -> grp_map(item_id, grp_id)',
	track_changes = 'ctid'
);

SELECT check_facts_parity() AS parity_after_fused_build;
SELECT
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 16384) <> 0 AS has_dual_excl_after_fused,
	((('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_s', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int) & 32768) <> 0 AS has_entity_month_after_fused;
SELECT count(*) AS problems_after_fused_build FROM sift.check('facts_s', heapallindexed => true);

RESET sift.test_limits;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
DROP FUNCTION check_facts_parity();
DROP TABLE facts, facts_heap, grp_map;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
