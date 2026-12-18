\set ECHO none
-- A preaggregate refresh skips the check of the sources whose epoch did not change since its last complete refresh.
-- New parts, a ledger written without epochs, column deltas and deletes each bring their sources back to the check;
-- the audit checks every skipped source again, and the answers match plain PostgreSQL.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;
CREATE SCHEMA unchanged_sources;
SET search_path = unchanged_sources, public;
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE FUNCTION pg_temp.ledger_format(regclass, int DEFAULT 0) RETURNS int
	AS '$libdir/pg_sift', 'sift_test_derived_format' LANGUAGE C;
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
CREATE FUNCTION pg_temp.audited(idx regclass) RETURNS bool LANGUAGE sql AS $$
	SELECT NOT s.more AND NOT s.busy FROM pg_temp.step(idx, 10, 0) s
$$;

CREATE TABLE facts (id bigint PRIMARY KEY, grp int NOT NULL, amount float8 NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, amount) WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 7, 1000) \g /dev/null
INSERT INTO facts SELECT p * 1000 + i, i % 4, (i % 7)::float8 FROM generate_series(0, 7) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c WHERE c.done \g /dev/null
SELECT 'fixture', count(*), sum(nparts - l0_parts) FROM sift._test_f2_partitions('facts_col');

CREATE INDEX totals ON facts USING sift_preagg (grp) INCLUDE (amount)
	WITH (base = facts_col, granularity = granule, refresh = manual);
SELECT 'built', pg_temp.audited('totals');
SELECT $$SELECT grp, sum(amount), count(*) FROM facts GROUP BY grp$$ AS q \gset

SELECT $$SELECT sift._test_f2_stage_flush('facts_col'), count(*) FROM sift._test_f2_partitions('facts_col') p
	WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo)$$ AS flush,
	$$SELECT count(*) FROM sift._test_f2_partitions('facts_col') p CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c
	WHERE p.l0_parts > 0 AND c.done$$ AS compact \gset

-- Rows added to two of eight partitions: the parts of the other partitions are not checked.
INSERT INTO facts VALUES (2300, 1, 10), (6300, 2, 20);
:flush \g /dev/null
:compact \g /dev/null
SELECT 'two partitions', one_step, checks <= 2 FROM pg_temp.refresh_once('totals');
SELECT 'two partitions parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');

-- A ledger written without epochs, as an upgraded index has: the next refresh checks every source and writes them.
SELECT 'legacy ledger', pg_temp.ledger_format('totals', 22);
INSERT INTO facts VALUES (3300, 3, 30);
:flush \g /dev/null
:compact \g /dev/null
SELECT 'legacy refresh', one_step, checks >= 8 FROM pg_temp.refresh_once('totals');
SELECT 'legacy rewritten', pg_temp.ledger_format('totals'), pg_temp.derived_same(:'q');
INSERT INTO facts VALUES (4300, 0, 40);
:flush \g /dev/null
:compact \g /dev/null
SELECT 'after legacy', one_step, checks <= 2 FROM pg_temp.refresh_once('totals');
SELECT 'after legacy parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');

-- A column delta of a measure in one partition: its parts are checked, and the audit finds no change elsewhere.
UPDATE facts SET amount = amount + 100 WHERE id IN (5001, 5002);
SELECT 'column delta', one_step, checks BETWEEN 1 AND 4 FROM pg_temp.refresh_once('totals');
SELECT 'column delta parity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
UPDATE facts SET amount = amount - 50 WHERE id = 7003;
SELECT 'column delta audited', pg_temp.audited('totals'), pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');

-- Deletes reach the parts when VACUUM folds them (which merges this small base): the audit checks the skipped sources.
DELETE FROM facts WHERE id IN (1005, 5100);
VACUUM (FREEZE) facts;
SELECT 'deletes audited', pg_temp.audited('totals'), pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DELETE FROM facts WHERE id IN (2010, 7020);
VACUUM (FREEZE) facts;
SELECT 'deletes again', pg_temp.audited('totals'), pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DROP SCHEMA unchanged_sources CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
