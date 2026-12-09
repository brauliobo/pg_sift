CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.async_maintenance = off;
\ir test/common/sql/col/scope/base.sql

CREATE TABLE pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
INSERT INTO pairs SELECT i, i % 16 FROM generate_series(1, 1600) i;
CREATE INDEX pairs_member_scope_key_sift_journal ON pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int, member int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 1600 + 1, i % 101 FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, member, amount) WITH (scope = 'scope_key: member -> pairs(member, scope_key)');
VACUUM (FREEZE, ANALYZE) facts, pairs;

DO $$ BEGIN PERFORM sift._test_f2_scope_build_stats(true); END $$;
SET sift.test_limits = 'compact_l0_max=2';
DO $$
BEGIN
	FOR batch IN 1..30 LOOP
		INSERT INTO facts SELECT 20000 + 128 * batch + i, i % 1600 + 1, i % 101 FROM generate_series(1, 128) i;
		PERFORM sift.col_promote('facts_col');
		PERFORM sift._test_f2_compact_step('facts_col', 0, 0);
	END LOOP;
END $$;
RESET sift.test_limits;
SELECT EXISTS (SELECT 1 FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1) AS compacted;
INSERT INTO pairs SELECT i, 0 FROM generate_series(1, 53) i WHERE i % 16 != 0;
SELECT sift._test_f2_scope_refresh('facts_col') = 0 AS deferred_pair_edit;
SELECT "full" = 0 AND parts = 0 AND dirty = 0 AND combined = 0 AS zero_scope_rewrites
FROM sift._test_f2_scope_build_stats();
SELECT same AND route IS NOT NULL AS keyed_summary_parity
FROM scope_read('SELECT count(*), sum(amount) FROM facts f JOIN pairs p USING (member) WHERE p.scope_key = 0');
SELECT same AND route IS NOT NULL AND coalesce(cube, '') = 'Corrected with changes' AS grouped_summary_parity
FROM scope_read('SELECT p.scope_key, count(*), sum(amount) FROM facts f JOIN pairs p USING (member) GROUP BY 1');
CREATE TABLE cow_pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
INSERT INTO cow_pairs SELECT i, CASE WHEN i <= 1600 THEN 1 ELSE 2 + i % 2048 END FROM generate_series(1, 12000) i;
CREATE INDEX cow_pairs_member_scope_key_sift_journal ON cow_pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
CREATE TABLE cow_facts (id int, member int, happened timestamptz, amount int, active bool) WITH (autovacuum_enabled = false);
INSERT INTO cow_facts SELECT i, i % 12000 + 1, timestamptz '2024-01-01' + i * interval '1 hour', i % 101, i % 2 = 0
FROM generate_series(1, 200000) i;  -- Enough time buckets to put the summary in independently allocated extents.
CREATE INDEX cow_facts_col ON cow_facts USING sift_col (member, happened, id, amount, active)
	WITH (scope = 'scope_key: member -> cow_pairs(member, scope_key)');
VACUUM (FREEZE, ANALYZE) cow_facts, cow_pairs;
DELETE FROM cow_pairs WHERE member BETWEEN 100 AND 1299;
SELECT sift._test_f2_scope_refresh('cow_facts_col') = 1 AS refreshed_bulk_edits;
SELECT extent_writes > 0, extent_reuses > 0, reused_bytes_written = 0 FROM sift._test_f2_scope_pack_stats();
SELECT same AS refreshed_parity FROM scope_read('SELECT count(*), sum(amount) FROM cow_facts f JOIN cow_pairs p USING (member) WHERE p.scope_key = 1');
SELECT count(*) = 0 AS scope_blocks_valid FROM sift.check('cow_facts_col', true);
DROP TABLE cow_facts, cow_pairs;
DROP TABLE facts, pairs;
DROP FUNCTION scope_run(text, text), scope_group_run(text), scope_reason_ok(text), scope_read(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
