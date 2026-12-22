\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;

CREATE TABLE mem1 (
	ent_id bigint NOT NULL,
	k1 bigint NOT NULL,
	PRIMARY KEY (ent_id, k1)
);

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	ent_id bigint NOT NULL,
	ts date NOT NULL,
	d1 int NOT NULL,
	val bigint NOT NULL,
	note text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO mem1 SELECT e, 1 FROM generate_series(1, 300) e;
INSERT INTO facts
SELECT ((e - 1) * 40 + r) AS id,
       e AS ent_id,
       date '2025-01-01' + (r % 28) AS ts,
       (e + r) % 20 AS d1,
       (e % 100) + r AS val,
       'orig' AS note
FROM generate_series(1, 300) e, generate_series(1, 40) r;

VACUUM (FREEZE, ANALYZE) facts, mem1;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, ts, d1, val, note)
	WITH (key_order = 'ent_id,ts', preagg = 'off', track_changes = 'ctid');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, ts)
	WITH (base = 'col_idx', pairs = 'mem1(ent_id, k1)', dims = 'd1', measures = 'val', refresh = 'manual');

\set q 'SELECT d1, count(*), sum(val), min(val), max(val) FROM facts f WHERE f.ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1) GROUP BY d1'

-- 1. Updating only an unreferenced column (note) folds column deltas during col_idx compaction;
--    scope_a must perform metadata-only handoff with 0 decoded rows and 0 full builds.
CREATE TEMP TABLE _gen(g bigint);
INSERT INTO _gen SELECT max(part_gen) FROM sift._test_f2_partitions('col_idx') p, sift._test_f2_parts('col_idx', p.part_id, p.key_lo);
UPDATE facts SET note = 'updated_batch' WHERE id BETWEEN 1 AND 5000;
CREATE TEMP TABLE _bump(x int); DROP TABLE _bump;
SELECT * FROM sift.maintain('col_idx') \g /dev/null
SELECT * FROM sift.maintain('col_idx') \g /dev/null
SELECT 'col_compacted', (SELECT max(part_gen) FROM sift._test_f2_partitions('col_idx') p, sift._test_f2_parts('col_idx', p.part_id, p.key_lo)) > (SELECT g FROM _gen);

SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('scope_a') \g /dev/null
SELECT 'unreferenced_handoff', full_builds, metadata_swaps, lineage_events_replayed, decoded_rows_by_partition
FROM sift._test_f2_scope_refresh_stats();
SELECT 'unreferenced_check', count(*) FROM sift.check('scope_a', true);
SELECT 'unreferenced_parity', pg_temp.derived_same(:'q');

-- 2. Updating a referenced measure column (val) must NOT perform metadata-only handoff
--    and must keep parity exact after compaction and scope refresh.
UPDATE facts SET val = val + 7 WHERE id BETWEEN 1 AND 5000;
CREATE TEMP TABLE _bump(x int); DROP TABLE _bump;
SELECT * FROM sift.maintain('col_idx') \g /dev/null
SELECT * FROM sift.maintain('col_idx') \g /dev/null

SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('scope_a') \g /dev/null
SELECT 'measure_no_handoff', metadata_swaps FROM sift._test_f2_scope_refresh_stats();
SELECT 'measure_check', count(*) FROM sift.check('scope_a', true);
SELECT 'measure_parity', pg_temp.derived_same(:'q');

-- 3. Updating a referenced dimension column (d1) must NOT perform metadata-only handoff
--    and must keep parity exact after compaction and scope refresh.
UPDATE facts SET d1 = (d1 + 1) % 20 WHERE id BETWEEN 1 AND 5000;
CREATE TEMP TABLE _bump(x int); DROP TABLE _bump;
SELECT * FROM sift.maintain('col_idx') \g /dev/null
SELECT * FROM sift.maintain('col_idx') \g /dev/null

SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift.maintain('scope_a') \g /dev/null
SELECT 'dim_no_handoff', metadata_swaps FROM sift._test_f2_scope_refresh_stats();
SELECT 'dim_check', count(*) FROM sift.check('scope_a', true);
SELECT 'dim_parity', pg_temp.derived_same(:'q');

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift_test, pg_sift;
