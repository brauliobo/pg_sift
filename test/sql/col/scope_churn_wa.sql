CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.async_maintenance = off;
\ir test/common/sql/col/scope/base.sql

CREATE TABLE pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
INSERT INTO pairs SELECT i, i % 16 FROM generate_series(1, 1600) i;
CREATE INDEX pairs_member_scope_key_sift_journal ON pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
CREATE TABLE regions (member int, region_key int, PRIMARY KEY (member, region_key));
INSERT INTO regions SELECT i, i % 16 FROM generate_series(1, 1600) i;
CREATE INDEX regions_journal ON regions USING sift_col (member, region_key) WITH (track_changes = 'ctid');
CREATE TABLE entity_types (member int PRIMARY KEY, kind text);
INSERT INTO entity_types SELECT i, 'a' FROM generate_series(1, 1600) i;
CREATE INDEX entity_types_journal ON entity_types USING sift_col (member) WITH (track_changes = 'member');
CREATE TABLE lookup_rules (id int PRIMARY KEY, kind text, label text, mapped text);
INSERT INTO lookup_rules VALUES (1, 'a', 'x', 'mapped');
CREATE INDEX lookup_rules_key ON lookup_rules (kind, label);
CREATE INDEX lookup_rules_journal ON lookup_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE TABLE facts (id int, member int, amount int, category int, score int, doc jsonb) WITH (autovacuum_enabled = false);
-- Keep a 200,000-row L2 baseline for the WAL and growth limits over both scopes and the lookup section.
INSERT INTO facts SELECT i, i % 1600 + 1, i % 101, i % 4, i % 5, '{"items":[{"label":"x"}]}' FROM generate_series(1, 200000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, member, amount, category, score, doc) WITH (
	rollup_columns = 'category, score: amount',
	paths = 'doc.items[]{label astext}',
	list_lookup = 'doc.items: member -> entity_types(member, kind) | lookup_rules(kind, label=label) -> (mapped)',
	scope = 'scope_key: member -> pairs(member, scope_key); region_key: member -> regions(member, region_key)');
VACUUM (FREEZE, ANALYZE) facts, pairs, regions;
CREATE FUNCTION pg_temp.derived_cubes(regclass)
RETURNS TABLE(gen bigint, granules int, covered int, supported boolean, bytes bigint)
AS '$libdir/pg_sift', 'sift_test_derived_list_cubes' LANGUAGE C STRICT;
SELECT EXISTS (SELECT 1 FROM pg_temp.derived_cubes('facts_col') WHERE covered > 0 AND supported AND bytes > 0) AS lookup_stored;
SELECT count(*) = 2 AS both_measure_only
FROM generate_series(0, 1) ord
WHERE sift._test_f2_scope_info('facts_col', ord) ~ 'flags=[0-9a-f]*[2367abef][0-9a-f]{5} ';
SELECT pg_current_wal_insert_lsn() AS churn_lsn, pg_relation_size('facts_col') AS churn_size \gset

DO $$ BEGIN PERFORM sift._test_f2_scope_build_stats(true); END $$;
SET sift.test_limits = 'compact_l0_max=2';
DO $$
BEGIN
	FOR batch IN 1..30 LOOP
		INSERT INTO facts SELECT 200000 + 128 * batch + i, i % 1600 + 1, i % 101, i % 4, i % 5,
			jsonb_build_object('items', jsonb_build_array(jsonb_build_object('label', 'x', 'payload',
				(SELECT string_agg(md5((128 * batch + i)::text || ':' || j::text), '') FROM generate_series(1, 32) j))))
		FROM generate_series(1, 128) i;
		PERFORM sift.col_promote('facts_col');
		PERFORM sift._test_f2_compact_step('facts_col', 0, 0);
	END LOOP;
END $$;
RESET sift.test_limits;
WITH churn AS (SELECT sum(pg_column_size(f)) AS bytes FROM facts f WHERE id > 200000)
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'churn_lsn') <= 2.5 * bytes + 262144 AS churn_wal_bounded,
       pg_relation_size('facts_col') - :churn_size <= 2.5 * bytes + 1048576 AS churn_growth_bounded
FROM churn;
SELECT EXISTS (SELECT 1 FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1) AS compacted;
INSERT INTO pairs SELECT i, 0 FROM generate_series(1, 53) i WHERE i % 16 != 0;
INSERT INTO regions SELECT i, 0 FROM generate_series(1, 53) i WHERE i % 16 != 0;
SELECT sift._test_f2_scope_refresh('facts_col') = 0 AS deferred_pair_edit;
SELECT "full" = 0 AND parts = 0 AND dirty = 0 AND combined = 0 AS zero_scope_rewrites
FROM sift._test_f2_scope_build_stats();
SELECT rel, key, keyed.same AND keyed.route IS NOT NULL AS keyed_summary_parity,
       grouped.same AND grouped.route IS NOT NULL AND grouped.cube = 'Corrected with changes' AS grouped_summary_parity
FROM (VALUES ('pairs', 'scope_key'), ('regions', 'region_key')) AS s(rel, key),
LATERAL scope_read(format('SELECT count(*), sum(amount) FROM facts JOIN %I USING (member) WHERE %I = 0', rel, key)) keyed,
LATERAL scope_read(format('SELECT %I, count(*), sum(amount) FROM facts JOIN %I USING (member) GROUP BY 1', key, rel)) grouped
ORDER BY rel;
CREATE TABLE cow_pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
INSERT INTO cow_pairs SELECT i, CASE WHEN i <= 1600 THEN 1 ELSE 2 + i % 2048 END FROM generate_series(1, 12000) i;
CREATE INDEX cow_pairs_member_scope_key_sift_journal ON cow_pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
CREATE TABLE cow_facts (id int, member int, happened timestamptz, amount int, active bool) WITH (autovacuum_enabled = false);
INSERT INTO cow_facts SELECT i, i % 12000 + 1, timestamptz '2024-01-01' + i * interval '1 hour', i % 101, i % 2 = 0
FROM generate_series(1, 200000) i;  -- Enough time buckets to put the summary in independently allocated extents.
CREATE INDEX CONCURRENTLY cow_facts_col ON cow_facts USING sift_col (member, happened, id, amount, active)
	WITH (scope = 'scope_key: member -> cow_pairs(member, scope_key)');
VACUUM (FREEZE, ANALYZE) cow_facts, cow_pairs;
DO $$ BEGIN PERFORM count(*) FROM scope_read('SELECT count(*), sum(amount) FROM cow_facts f JOIN cow_pairs p USING (member) WHERE p.scope_key = 1000'); END $$;
DELETE FROM cow_pairs WHERE member BETWEEN 100 AND 1299;
SELECT pg_current_wal_insert_lsn() AS refresh_lsn \gset
SELECT sift._test_f2_scope_refresh('cow_facts_col') = 1 AS refreshed_bulk_edits;
SELECT extent_writes > 0 AS dirty_extents, extent_reuses > 9 * extent_writes AS mostly_reused,
       reused_bytes_written = 0 AS zero_reused_writes,
       pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'refresh_lsn') <= 1.15 * extent_payload_written + 131072 AS refresh_wal_bounded,
       extent_bytes_written <= 1.25 * extent_payload_written + 131072 AS refresh_writes_bounded
FROM sift._test_f2_scope_pack_stats();
-- Open the new root and its directories before testing the warmed payload.
DO $$ BEGIN PERFORM sift._test_f2_scope_info('cow_facts_col', 0); PERFORM sift._test_f2_scope_pack_stats(true); END $$;
SELECT same AND route IS NOT NULL AS untouched_parity
FROM scope_read('SELECT count(*), sum(amount) FROM cow_facts f JOIN cow_pairs p USING (member) WHERE p.scope_key = 1000');
SELECT reused_decompressed_bytes = 0 AS no_reused_decompression, reused_hot_hits > 0 AND reused_hot_misses = 0 AS all_extent_hits
FROM sift._test_f2_scope_pack_stats();
SELECT same AS refreshed_parity FROM scope_read('SELECT count(*), sum(amount) FROM cow_facts f JOIN cow_pairs p USING (member) WHERE p.scope_key = 1');
SELECT pg_relation_size('cow_facts_col') AS settled_size \gset
CREATE TEMP TABLE refresh_cycles (refreshed bool);
\set ECHO none
SELECT stmt
FROM generate_series(1, 10) n CROSS JOIN LATERAL
  (VALUES (1, CASE WHEN n % 2 = 1 THEN 'INSERT INTO cow_pairs SELECT i, 1 FROM generate_series(100,1299) i' ELSE 'DELETE FROM cow_pairs WHERE member BETWEEN 100 AND 1299' END),
          (2, 'INSERT INTO refresh_cycles SELECT sift._test_f2_scope_refresh(''cow_facts_col'') = 1'),
          (3, 'VACUUM cow_facts')) q(k, stmt)
ORDER BY n, k \gexec
\set ECHO all
SELECT count(*) = 10 AND bool_and(refreshed) AS repeated_refreshes,
       pg_relation_size('cow_facts_col') - :settled_size <= 262144 AS repeated_refresh_growth_bounded
FROM refresh_cycles;
SELECT count(*) = 0 AS scope_blocks_valid FROM sift.check('cow_facts_col', true);
DROP TABLE cow_facts, cow_pairs;
DROP TABLE facts, pairs, regions, entity_types, lookup_rules;
CREATE TABLE wa4_pairs (member int, scope_key int, PRIMARY KEY (member, scope_key));
INSERT INTO wa4_pairs SELECT i, CASE WHEN i <= 20 THEN 1 ELSE 2 + i % 16 END FROM generate_series(1, 2000) i;
CREATE INDEX wa4_pairs_journal ON wa4_pairs USING sift_col (member, scope_key) WITH (track_changes = 'ctid');
CREATE TABLE wa4_facts (id int, member int, happened timestamptz, amount int, cat int, sub int) WITH (autovacuum_enabled = false);
INSERT INTO wa4_facts
SELECT i,
       CASE WHEN i <= 40 THEN 1 ELSE 2 + (i % 1999) END,
       timestamptz '2025-01-01' + ((i / 1000) * interval '1 day') + ((i % 20) * interval '1 minute'),
       i % 100,
       i % 4,
       i % 5
FROM generate_series(1, 49152) i;
CREATE INDEX wa4_facts_col ON wa4_facts USING sift_col (member, happened, id, amount, cat, sub)
	WITH (rollup_columns = 'cat, sub: amount', scope = 'scope_key: member -> wa4_pairs(member, scope_key)');
VACUUM (FREEZE, ANALYZE) wa4_facts, wa4_pairs;
SELECT sift._test_f2_scope_info('wa4_facts_col', 0) ~ 'flags=[0-9a-f]*[2367abef][0-9a-f]{5} ' AS wa4_meas_only;
DO $$ BEGIN PERFORM sift._test_f2_scope_build_stats(true); END $$;
DELETE FROM wa4_pairs WHERE member = 1;
SELECT sift._test_f2_scope_refresh('wa4_facts_col', true) = 1 AS wa4_refreshed_1member;
SELECT granules <= 2 AS wa4_reread_bounded FROM sift._test_f2_scope_build_stats(true);
SELECT count(*) = 0 AS wa4_parity FROM (
	SELECT k.scope_key, k.rows, k.sums FROM sift._test_f2_scope_keys('wa4_facts_col', 0) k
	EXCEPT ALL
	SELECT p.scope_key, count(*), ARRAY[sum(f.id), sum(f.amount), sum(f.cat), sum(f.sub)]::float8[]
	FROM wa4_facts f JOIN wa4_pairs p USING (member) GROUP BY 1
) diff;
DROP TABLE wa4_facts, wa4_pairs;
DROP FUNCTION scope_run(text, text), scope_group_run(text), scope_reason_ok(text), scope_read(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
