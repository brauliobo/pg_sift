\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '32MB';
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64';

-- Verify exact aggregate and TopK parity when a single compacted part_gen is
-- split across multiple non-contiguous summary slots (distinct base and
-- phys_first) and then receives column-delta UPDATEs and DV DELETEs.
CREATE TABLE split_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO split_pairs
SELECT m, CASE WHEN m <= 80 THEN 1 ELSE ((m - 1) / 40) + 1 END
FROM generate_series(1, 160) m;

CREATE TABLE split_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL,
	active bool NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX split_facts_base ON split_facts
	USING sift_col (id, member_id, event_day, kind, metric, active)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

SELECT 'split=' || sift._test_f2_split_many('split_facts_base', 1, NULL, 1, 80);

-- Partition 1 initial part: members 1..40 (2 granules, phys_first = 0).
INSERT INTO split_facts
SELECT i, 1 + ((i - 1) % 40), date '2025-01-01' + ((i - 1) / 40),
	i % 4, 100 + ((i * 19) % 500), (i % 11) <> 0
FROM generate_series(1, 128) i;

-- Partition 2: members 81..160 (2 granules).
INSERT INTO split_facts
SELECT 1000 + i, 81 + ((i - 1) % 80), date '2025-01-01' + ((i - 1) / 80),
	i % 4, 100 + ((i * 19) % 500), (i % 11) <> 0
FROM generate_series(1, 128) i;

SELECT bool_or(sift._test_f2_slab_flush('split_facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('split_facts_base') WHERE has_slab \g /dev/null

ANALYZE split_facts, split_pairs;

CREATE INDEX split_facts_scope ON split_facts USING sift_scope (member_id, event_day)
	WITH (base = 'split_facts_base',
		  pairs = 'split_pairs(member_id, scope_key)',
		  dims = 'kind',
		  measures = 'metric',
		  ring_cols = 'id, kind, metric',
		  topk = '12',
		  refresh = 'manual')
	WHERE active;

-- Partition 1 second non-overlapping part: members 41..80 (2 granules appended at tail).
INSERT INTO split_facts
SELECT 2000 + i, 41 + ((i - 1) % 40), date '2025-02-01' + ((i - 1) / 40),
	i % 4, 210 + (i % 90), true
FROM generate_series(1, 128) i;

SELECT bool_or(sift._test_f2_slab_flush('split_facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('split_facts_base') WHERE has_slab \g /dev/null

SELECT busy FROM sift.maintain('split_facts_scope') \g /dev/null

-- Compact Partition 1 into one part_gen; maintain leaves two non-contiguous
-- runs for the same part_gen (phys_first=0 and phys_first=2).
WITH p1 AS (
	SELECT part_id, key_lo
	FROM sift._test_f2_partitions('split_facts_base')
	ORDER BY key_lo NULLS FIRST LIMIT 1
),
gens AS (
	SELECT p1.part_id, p1.key_lo, array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM p1, sift._test_f2_parts('split_facts_base', p1.part_id, p1.key_lo) p
	GROUP BY p1.part_id, p1.key_lo
)
SELECT 'compacted=' || sift._test_f2_scope_compact_bridged('split_facts_base', gens.part_id, gens.key_lo, gens.ids)
FROM gens;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT busy FROM sift.maintain('split_facts_scope') \g /dev/null
SELECT format('handoff full_builds=%s swaps=%s', full_builds, metadata_swaps)
FROM sift._test_f2_scope_refresh_stats(false);

CREATE FUNCTION check_split_parity(label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	agg_diffs bigint;
	top_diffs bigint;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);

	CREATE TEMP TABLE _got_agg ON COMMIT DROP AS
	SELECT d.scope_key, f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
	FROM split_facts f JOIN split_pairs d USING (member_id)
	WHERE d.scope_key IN (1, 2, 3, 4) AND f.active
	GROUP BY d.scope_key, f.kind;

	CREATE TEMP TABLE _got_top ON COMMIT DROP AS
	SELECT id, member_id, event_day, kind, metric
	FROM split_facts
	WHERE active AND member_id IN (SELECT member_id FROM split_pairs WHERE scope_key = 1)
	ORDER BY metric DESC, id DESC LIMIT 12;

	PERFORM set_config('sift.agg_force', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);

	CREATE TEMP TABLE _exp_agg ON COMMIT DROP AS
	SELECT d.scope_key, f.kind, count(*) AS c, sum(f.metric) AS s, min(f.metric) AS mn, max(f.metric) AS mx
	FROM split_facts f JOIN split_pairs d USING (member_id)
	WHERE d.scope_key IN (1, 2, 3, 4) AND f.active
	GROUP BY d.scope_key, f.kind;

	CREATE TEMP TABLE _exp_top ON COMMIT DROP AS
	SELECT id, member_id, event_day, kind, metric
	FROM split_facts
	WHERE active AND member_id IN (SELECT member_id FROM split_pairs WHERE scope_key = 1)
	ORDER BY metric DESC, id DESC LIMIT 12;

	SELECT
		(SELECT count(*) FROM (SELECT * FROM _got_agg EXCEPT ALL SELECT * FROM _exp_agg) d1) +
		(SELECT count(*) FROM (SELECT * FROM _exp_agg EXCEPT ALL SELECT * FROM _got_agg) d2),
		(SELECT count(*) FROM (SELECT * FROM _got_top EXCEPT ALL SELECT * FROM _exp_top) d3) +
		(SELECT count(*) FROM (SELECT * FROM _exp_top EXCEPT ALL SELECT * FROM _got_top) d4)
	INTO agg_diffs, top_diffs;

	DROP TABLE _got_agg, _got_top, _exp_agg, _exp_top;
	RETURN format('%s agg_diffs=%s top_diffs=%s', label, agg_diffs, top_diffs);
END $$;

-- 1) Pure DELETEs flushed to deletion vector on the split part_gen (exercises DV mini-delta cache).
DELETE FROM split_facts WHERE id IN (14, 16, 2014, 2016);
VACUUM split_facts;
SELECT check_split_parity('after_dv_delete');
SELECT check_split_parity('after_dv_delete_cached');

-- 2) Column-delta UPDATEs on rows in both runs of the split part_gen.
UPDATE split_facts SET metric = metric + 5 WHERE id IN (10, 12, 2010, 2012);
SELECT check_split_parity('after_update');

-- 3) Heavy pair-edit (>64 members) overlay fallback on the split part_gen (exercises ent_batch.c fold_part).
INSERT INTO split_pairs
SELECT m, 1
FROM generate_series(81, 150) m
ON CONFLICT DO NOTHING;
SELECT check_split_parity('after_heavy_pair_edit');

SELECT 'check_errors=' || count(*) FROM sift.check('split_facts_scope', true);

DROP FUNCTION check_split_parity(text);
DROP TABLE split_facts, split_pairs;
DROP EXTENSION pg_sift_test, pg_sift;
