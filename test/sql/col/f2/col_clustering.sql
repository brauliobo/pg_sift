-- Format major 2: sift.col_clustering of an index with a scope reads the zones of the leaves its parts store. The derived scope key (leaf "<key>#scope") comes after
-- them in the schema and no part stores it: its zones were read one leaf past the end of the zone section of every part (a segment reported corrupted).
-- The index has several parts (a build, writes since, a compaction) and dead rows; the scope key reports no zoned unit, the other leaves their metrics.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE cc_scope (dim_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (dim_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO cc_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, 500) m, generate_series(0, 2) j WHERE j < m % 4;
CREATE INDEX cc_scope_journal ON cc_scope USING sift_col (dim_id, grp_id) WITH (track_changes = 'ctid');
CREATE TABLE cc_ev (id int, dim_id int, day int, grp int, rnd int, val int) WITH (autovacuum_enabled = false);
INSERT INTO cc_ev SELECT i, 1 + i % 500, i / 300, i % 50, abs(hashint4(i)) % 100000, i % 1000 FROM generate_series(1, 40000) i;
CREATE INDEX cc_col ON cc_ev USING sift_col (id, dim_id, day, grp, rnd, val) WITH (scope = 'grp_id: dim_id -> cc_scope(dim_id, grp_id)');
INSERT INTO cc_ev SELECT i, 1 + i % 500, i / 300, i % 50, abs(hashint4(i)) % 100000, i % 1000 FROM generate_series(40001, 48000) i;
DELETE FROM cc_ev WHERE id % 11 = 0;
VACUUM cc_ev;
SELECT sift.col_promote('cc_col') >= 0 AS promoted;
INSERT INTO cc_ev SELECT i, 1 + i % 500, i / 300, i % 50, abs(hashint4(i)) % 100000, i % 1000 FROM generate_series(48001, 50000) i;

SELECT leaf, path, units > 1 AS several_units, zoned_units = units AS all_zoned, zoned_units = 0 AS none_zoned, useful_pct BETWEEN 0 AND 100 AS useful_in_range,
       point_units BETWEEN 1 AND units AS point_in_range, verdict IS NOT NULL AS has_verdict
FROM sift.col_clustering('cc_col') ORDER BY leaf;

DROP TABLE cc_ev, cc_scope;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
