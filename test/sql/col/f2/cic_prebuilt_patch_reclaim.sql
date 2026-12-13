-- Concurrent scoped index build, update/delete churn, and quarantined-tail reclamation
-- with end-to-end SeqScan parity and corruption checks.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + (e * 31 + j * 13) % 48
FROM generate_series(1, 600) e, generate_series(0, 2) j
WHERE j <= e % 3
ON CONFLICT DO NOTHING;
CREATE INDEX entity_groups_journal ON entity_groups
	USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metrics int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + (i * 7919) % 600,
       timestamptz '2026-01-01' + i * interval '7 minutes',
       i % 1000
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) facts, entity_groups;

SET max_parallel_maintenance_workers = 0;
CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metrics)
	WITH (key_order = 'entity_id, id', track_changes = 'ctid',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');

CREATE FUNCTION pg_temp.scope_diffs() RETURNS int8 LANGUAGE plpgsql AS $$
DECLARE
	diffs int8;
BEGIN
	CREATE TEMP TABLE _s_ans ON COMMIT DROP AS
		SELECT g.group_id, count(*) AS cnt, sum(f.metrics) AS sm
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id BETWEEN 1 AND 32
		GROUP BY 1;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	CREATE TEMP TABLE _h_ans ON COMMIT DROP AS
		SELECT g.group_id, count(*) AS cnt, sum(f.metrics) AS sm
		FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id BETWEEN 1 AND 32
		GROUP BY 1;
	SELECT (SELECT count(*) FROM (TABLE _s_ans EXCEPT ALL TABLE _h_ans) d1)
	     + (SELECT count(*) FROM (TABLE _h_ans EXCEPT ALL TABLE _s_ans) d2)
	INTO diffs;
	RETURN diffs;
END $$;

SELECT pg_temp.scope_diffs() = 0 AS initial_parity,
       (SELECT count(*) FROM sift.check('facts_cic', true, 50)) = 0 AS initial_check,
       (SELECT count(*) FROM sift.col_scope_verify('facts_cic', 12)) = 0 AS initial_scope_ok;

-- Apply pair and fact churn, flush pending L0 slabs, then quarantine >= 25% of index blocks and shrink via maintenance.
INSERT INTO entity_groups VALUES (601, 1), (602, 2) ON CONFLICT DO NOTHING;
INSERT INTO facts
SELECT 20000 + g, 601 + (g % 2), timestamptz '2026-06-01' + g * interval '5 minutes', g * 10
FROM generate_series(1, 200) g;
DELETE FROM facts WHERE id <= 4000;
VACUUM facts;
SELECT coalesce(bool_or(sift._test_f2_slab_flush('entity_groups_journal', part_id, key_lo)), false) AS ej_flushed
FROM sift._test_f2_partitions('entity_groups_journal') WHERE has_slab \gset
SELECT coalesce(bool_or(sift._test_f2_slab_flush('facts_cic', part_id, key_lo)), false) AS fc_flushed
FROM sift._test_f2_partitions('facts_cic') WHERE has_slab \gset

SELECT relation_blocks AS base_hw FROM sift.space('facts_cic') \gset
SELECT (sift._test_f2_alloc('facts_cic', greatest(16, (:base_hw + 2) / 3))).start AS qblk \gset
SELECT sift._test_f2_extend_file('facts_cic', :qblk + greatest(16, (:base_hw + 2) / 3)) > 0 AS extended \gset
SELECT pg_relation_size('facts_cic') AS sz_before \gset
SELECT sift._test_f2_release('facts_cic', :qblk, greatest(16, (:base_hw + 2) / 3), 'next_xid');
SELECT NOT busy AS maintained FROM sift.maintain('facts_cic');

SELECT pg_relation_size('facts_cic') < :sz_before AS shrank,
       pending_blocks = 0 AS quarantine_cleared
FROM sift.space('facts_cic');
SELECT pg_temp.scope_diffs() = 0 AS post_reclaim_parity,
       (SELECT count(*) FROM sift.check('facts_cic', true, 50)) = 0 AS post_reclaim_check;

RESET max_parallel_maintenance_workers;
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test, pg_sift;
