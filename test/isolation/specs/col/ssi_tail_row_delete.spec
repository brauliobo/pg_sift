# SERIALIZABLE through a sift_col index: s2 reads the mark that s1 then writes, and deletes a row that the index holds as a heap reference and
# commits before s1 scans it. s1 still sees the row, and the search of the heap for it fails with 40001 while the page is locked. The cursor
# released that page before the abort had freed the lock, which stopped a server built with assertions.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_marker (id int);
	CREATE TABLE iso_heap (grp int NOT NULL, bal int NOT NULL, id int NOT NULL) WITH (autovacuum_enabled = false);
	INSERT INTO iso_heap SELECT g % 4, g, g FROM generate_series(1, 4000) g;
	CREATE INDEX iso_col ON iso_heap USING sift_col (grp, bal, id);
}
setup { VACUUM (FREEZE, ANALYZE) iso_heap; }
teardown { DROP TABLE iso_heap, iso_marker; }
session s1
setup		{ SET max_parallel_workers_per_gather = 0; SET sift.agg_force = on; }
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS snapshot_taken; }
step w1		{ INSERT INTO iso_marker VALUES (1); }
step r_idx	{ SET LOCAL sift.enable_agg = off; SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SELECT id FROM iso_heap WHERE grp = 1 AND bal = 4001; }
step c1		{ COMMIT; }
session s2
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2		{ SELECT count(*) FROM iso_marker; }
step dr		{ DELETE FROM iso_heap WHERE id = 4001; }
step c2		{ COMMIT; }
step i0		{ INSERT INTO iso_heap VALUES (1, 4001, 4001); }

permutation i0 b1 b2 r2 w1 dr c2 r_idx c1
