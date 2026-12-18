\set ECHO none
-- A refresh of a preaggregate checks the sources that changed since its last refresh, not every part of the base:
-- three rows added to a base of 64 parts in one partition cost no check of the 64 parts and one step, and the answers
-- match plain PostgreSQL after a serial and a parallel refresh.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET sift.agg_force = on;
CREATE SCHEMA changed_parts;
SET search_path = changed_parts, public;
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE FUNCTION pg_temp.checks() RETURNS bigint LANGUAGE sql AS $$
	SELECT backend_visits FROM sift._test_phases()
	WHERE phase_id = 'col.derived.stream' AND resource_id = 'derived_source_current.visits'
$$;
CREATE FUNCTION pg_temp.refresh_once(idx regclass, OUT one_step bool, OUT checks bigint) LANGUAGE plpgsql AS $$
DECLARE before bigint;
BEGIN
	PERFORM set_config('sift.test_derived_change_audit', 'off', true);
	before := pg_temp.checks();
	SELECT NOT s.more AND NOT s.busy INTO one_step FROM pg_temp.step(idx, 10, 0) s;
	checks := pg_temp.checks() - before;
END $$;

CREATE TABLE facts (id bigint PRIMARY KEY, grp int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, amount) WITH (key_order = 'id', preagg = 'off');
\o /dev/null
SELECT format('INSERT INTO facts SELECT %s * 256 + i, i %% 5, i FROM generate_series(1, 256) i', p),
	'SELECT sift._test_f2_stage_flush(''facts_col'')',
	'SELECT count(*) FROM sift._test_f2_partitions(''facts_col'') p WHERE p.has_slab AND sift._test_f2_slab_flush(''facts_col'', p.part_id, p.key_lo)',
	'SELECT count(*) FROM sift._test_f2_partitions(''facts_col'') p CROSS JOIN LATERAL sift._test_f2_compact(''facts_col'', p.part_id, p.key_lo, '
	'ARRAY(SELECT part_gen FROM sift._test_f2_parts(''facts_col'', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done'
FROM generate_series(0, 63) p \gexec
\o
SELECT 'fixture', count(*), sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('facts_col');

CREATE INDEX totals ON facts USING sift_preagg (grp) INCLUDE (amount)
	WITH (base = facts_col, granularity = granule, refresh = manual);
SELECT 'built', NOT busy FROM sift.maintain('totals');
SELECT $$SELECT grp, sum(amount), count(*) FROM facts GROUP BY grp$$ AS q \gset

SELECT $$SELECT sift._test_f2_stage_flush('facts_col'),
	(SELECT count(*) FROM sift._test_f2_partitions('facts_col') p WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo)),
	(SELECT count(*) FROM sift._test_f2_partitions('facts_col') p CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done)$$ AS promote \gset

INSERT INTO facts VALUES (100001, 1, 1000), (100002, 2, 2000), (100003, 3, 3000);
:promote \g /dev/null
SELECT 'serial refresh', one_step, checks <= 3 FROM pg_temp.refresh_once('totals');
SELECT 'serial parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');

SET max_parallel_maintenance_workers = 2;
INSERT INTO facts VALUES (100004, 4, 4000), (100005, 0, 5000), (100006, 1, 6000);
:promote \g /dev/null
SELECT 'parallel refresh', one_step, checks <= 3 FROM pg_temp.refresh_once('totals');
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT 'parallel parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
SELECT 'unchanged refresh', one_step, checks = 0 FROM pg_temp.refresh_once('totals');
INSERT INTO facts VALUES (100007, 2, 7000);
:promote \g /dev/null
SELECT 'audited refresh', NOT more AND NOT busy FROM pg_temp.step('totals', 10, 0);
SELECT 'audited parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DROP SCHEMA changed_parts CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
