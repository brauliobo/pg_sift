-- Fused scope build holds() preservation under serial, parallel, and parallel CIC
-- with member-clustered key_order and 95%-NULL exclusion column, followed by 4 rounds
-- of 25% DELETE + INSERT + VACUUM + sift.maintain() preserving SIFT_SMETA_ENTITY_MONTH
-- and SIFT_SMETA_DUAL_EXCL with zero check problems and exact Sift Scope Summary parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
SET min_parallel_table_scan_size = 0;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- Member-clustered mapping: 80 entities -> 40 groups (2 consecutive entities per group)
INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) / 2)
FROM generate_series(1, 80) e;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric int NOT NULL,
	excl_col timestamptz
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 60000 rows spanning 3 months with 95%-NULL excl_col (triggers SIFT_SMETA_DUAL_EXCL + SIFT_SMETA_ENTITY_MONTH)
INSERT INTO facts
SELECT i,
	1 + (((i::int8 * 2654435761) >> 16) % 80)::int,
	timestamptz '2025-01-01 00:00:00+00' + (i % 8640) * interval '10 minutes',
	(i * 31) % 500,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 60000) i; -- 60k rows forces multi-part member-clustered builds under 2MB maintenance_work_mem to exercise holds() across serial/parallel/CIC
VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE FUNCTION sinfo(idx regclass, what text) RETURNS bigint LANGUAGE sql AS
$$ SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint $$;

CREATE FUNCTION sflags(idx regclass) RETURNS int LANGUAGE sql AS
$$ SELECT ('x' || lpad((regexp_match(sift._test_f2_scope_info(idx, 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int $$;

CREATE FUNCTION check_scope_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	d bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL enable_indexonlyscan = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	IF NOT (jsonb_path_exists(j, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND NOT jsonb_path_exists(j, '$.**."Scope Fallback"')) THEN
		RETURN 'NO_SCOPE_SUMMARY:' || coalesce(j->0->'Plan'->>'Custom Plan Provider', '?')
			|| '/' || coalesce(j->0->'Plan'->>'Scope Fallback', '-');
	END IF;
	EXECUTE 'CREATE TEMP TABLE _sa ON COMMIT DROP AS ' || q;
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'CREATE TEMP TABLE _sb ON COMMIT DROP AS ' || q;
	SELECT (SELECT count(*) FROM (SELECT * FROM _sa EXCEPT ALL SELECT * FROM _sb) x)
	     + (SELECT count(*) FROM (SELECT * FROM _sb EXCEPT ALL SELECT * FROM _sa) y)
	INTO d;
	DROP TABLE _sa, _sb;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL enable_indexonlyscan = on;
	RETURN CASE WHEN d = 0 THEN 'ok' ELSE 'DIFF:' || d END;
END $$;

SET maintenance_work_mem = '2MB';

-- 1. Serial CREATE INDEX (member-clustered key_order = 'entity_id, event_date')
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, metric, excl_col)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	      track_changes = 'ctid');

SELECT
	sinfo('facts_s', 'fused') >= 1 AS s_fused_ok,
	sinfo('facts_s', 'declined') = 0 AS s_no_decline,
	sinfo('facts_s', 'reread_granules') = 0 AS s_zero_reread,
	(sflags('facts_s') & 32768) <> 0 AS s_entity_month,
	(sflags('facts_s') & 16384) <> 0 AS s_dual_excl,
	(SELECT count(*) FROM sift.check('facts_s')) AS s_problems;

SELECT sinfo('facts_s', 'fused') AS prev_fused,
	sinfo('facts_s', 'declined') AS prev_declined,
	sinfo('facts_s', 'reread_granules') AS prev_reread \gset

-- 2. Parallel CREATE INDEX (max_parallel_maintenance_workers = 2)
SET max_parallel_maintenance_workers = 2;
CREATE INDEX facts_p ON facts USING sift_col (id, entity_id, event_date, metric, excl_col)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	      track_changes = 'ctid');

SELECT
	sinfo('facts_p', 'fused') > :prev_fused AS p_fused_ok,
	sinfo('facts_p', 'declined') = :prev_declined AS p_no_decline,
	sinfo('facts_p', 'reread_granules') = :prev_reread AS p_zero_reread,
	(sflags('facts_p') & 32768) <> 0 AS p_entity_month,
	(sflags('facts_p') & 16384) <> 0 AS p_dual_excl,
	(SELECT count(*) FROM sift.check('facts_p')) AS p_problems;

SELECT sinfo('facts_p', 'fused') AS prev_fused,
	sinfo('facts_p', 'declined') AS prev_declined,
	sinfo('facts_p', 'reread_granules') AS prev_reread \gset
DROP INDEX facts_p;

-- 3. Parallel CREATE INDEX CONCURRENTLY (max_parallel_maintenance_workers = 2)
CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metric, excl_col)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	      track_changes = 'ctid');

SELECT
	sinfo('facts_cic', 'fused') > :prev_fused AS cic_fused_ok,
	sinfo('facts_cic', 'declined') = :prev_declined AS cic_no_decline,
	sinfo('facts_cic', 'reread_granules') = :prev_reread AS cic_zero_reread,
	(sflags('facts_cic') & 32768) <> 0 AS cic_entity_month,
	(sflags('facts_cic') & 16384) <> 0 AS cic_dual_excl,
	(SELECT count(*) FROM sift.check('facts_cic')) AS cic_problems;
DROP INDEX facts_cic;

-- 4. 4 rounds of 25% DELETE + INSERT + VACUUM + sift.maintain() preserving ENTITY_MONTH + DUAL_EXCL
SET maintenance_work_mem = '32MB';

-- Round 1
DELETE FROM facts WHERE id % 4 = 1 AND id <= 60000;
INSERT INTO facts
SELECT 70000 + i, 1 + (((i::int8 * 2654435761) >> 16) % 80)::int,
	timestamptz '2025-01-01 00:00:00+00' + (i % 8640) * interval '10 minutes',
	(i * 29) % 400,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 15000) i;
VACUUM facts;
SELECT NOT busy AS r1_maint FROM sift.maintain('facts_s');
SELECT
	(sflags('facts_s') & 32768) <> 0 AS r1_em,
	(sflags('facts_s') & 16384) <> 0 AS r1_excl,
	(SELECT count(*) FROM sift.check('facts_s')) AS r1_problems,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1') AS r1_all,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL') AS r1_live;

-- Round 2
DELETE FROM facts WHERE id % 4 = 2 AND id <= 60000;
INSERT INTO facts
SELECT 90000 + i, 1 + (((i::int8 * 2654435761) >> 16) % 80)::int,
	timestamptz '2025-01-01 00:00:00+00' + (i % 8640) * interval '10 minutes',
	(i * 37) % 450,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 15000) i;
VACUUM facts;
SELECT NOT busy AS r2_maint FROM sift.maintain('facts_s');
SELECT
	(sflags('facts_s') & 32768) <> 0 AS r2_em,
	(sflags('facts_s') & 16384) <> 0 AS r2_excl,
	(SELECT count(*) FROM sift.check('facts_s')) AS r2_problems,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 10') AS r2_all,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 10 AND f.excl_col IS NULL') AS r2_live;

-- Round 3
DELETE FROM facts WHERE id % 4 = 3 AND id <= 60000;
INSERT INTO facts
SELECT 110000 + i, 1 + (((i::int8 * 2654435761) >> 16) % 80)::int,
	timestamptz '2025-01-01 00:00:00+00' + (i % 8640) * interval '10 minutes',
	(i * 41) % 350,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 15000) i;
VACUUM facts;
SELECT NOT busy AS r3_maint FROM sift.maintain('facts_s');
SELECT
	(sflags('facts_s') & 32768) <> 0 AS r3_em,
	(sflags('facts_s') & 16384) <> 0 AS r3_excl,
	(SELECT count(*) FROM sift.check('facts_s')) AS r3_problems,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 25') AS r3_all,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 25 AND f.excl_col IS NULL') AS r3_live;

-- Round 4
DELETE FROM facts WHERE id % 4 = 0 AND id <= 60000;
INSERT INTO facts
SELECT 130000 + i, 1 + (((i::int8 * 2654435761) >> 16) % 80)::int,
	timestamptz '2025-01-01 00:00:00+00' + (i % 8640) * interval '10 minutes',
	(i * 43) % 300,
	CASE WHEN i % 20 = 0 THEN timestamptz '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 15000) i;
VACUUM facts;
SELECT NOT busy AS r4_maint FROM sift.maintain('facts_s');
SELECT
	(sflags('facts_s') & 32768) <> 0 AS r4_em,
	(sflags('facts_s') & 16384) <> 0 AS r4_excl,
	(SELECT count(*) FROM sift.check('facts_s')) AS r4_problems,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 40') AS r4_all,
	check_scope_parity('SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 40 AND f.excl_col IS NULL') AS r4_live;

DROP TABLE facts, entity_groups;
DROP FUNCTION sinfo(regclass, text), sflags(regclass), check_scope_parity(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
