-- A parallel build of a scoped index that gets fewer workers than it asked for, or none: the leader commits only the parts of the participants that came (the slots of the others
-- are empty), the summaries begun for the workers are dropped for the serial build to begin its own, and a build an error cuts short leaves the session's settings as they were.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE TABLE grp_tenant (grp int PRIMARY KEY, tenant int NOT NULL);
INSERT INTO grp_tenant SELECT g, g % 7 FROM generate_series(0, 99) g;
CREATE INDEX ON grp_tenant (grp, tenant);
CREATE TABLE items (id bigint, grp int, v int);
INSERT INTO items SELECT i, i % 100, hashint4(i) % 1000 FROM generate_series(1, 50000) i;
ALTER TABLE items SET (parallel_workers = 4);
VACUUM (FREEZE, ANALYZE) items;
SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 4;

-- the rows of the heap, grouped as the index answers them
CREATE FUNCTION items_match(idx text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE heap_sum numeric; idx_sum numeric;
BEGIN
	SELECT sum(v) INTO heap_sum FROM items WHERE grp < 50;
	SET LOCAL enable_seqscan = off;
	SELECT sum(v) INTO idx_sum FROM items WHERE grp < 50;
	RETURN heap_sum = idx_sum AND (SELECT count(*) = 0 FROM sift.check(idx::regclass, true));
END $$;

-- one worker of the four asked for: the slots of the three that never came are not read
SET max_parallel_workers = 1;
SET sift.test_par_workers = 0;
CREATE INDEX items_p1 ON items USING sift_col (id, grp, v) WITH (key_order = 'grp, id', scope = 'tenant: grp -> grp_tenant(grp, tenant)');
SELECT current_setting('sift.test_par_workers')::int AS workers_started;
SELECT count(*) >= 2 AS p1_partitioned FROM sift._test_f2_partitions('items_p1');
SELECT items_match('items_p1') AS p1_matches;
DROP INDEX items_p1;

-- one partition (no key order to split on): the participants stage their rows in address order and one merge writes the partition; the slots of the three that did not come are empty
SET sift.test_par_workers = 0;
CREATE INDEX items_h1 ON items USING sift_col (id, grp, v);
SELECT current_setting('sift.test_par_workers')::int AS workers_started;
SELECT count(*) AS h1_partitions FROM sift._test_f2_partitions('items_h1');
SELECT items_match('items_h1') AS h1_matches;
DROP INDEX items_h1;

-- no worker at all: the leader builds alone, with summaries of its own
SET max_parallel_workers = 0;
SET sift.test_par_workers = 0;
CREATE INDEX items_p0 ON items USING sift_col (id, grp, v) WITH (key_order = 'grp, id', scope = 'tenant: grp -> grp_tenant(grp, tenant)');
SELECT current_setting('sift.test_par_workers')::int AS workers_started;
SELECT items_match('items_p0') AS p0_matches;
DROP INDEX items_p0;

-- a parallel unique build that fails on a duplicate: the error is caught and the setting the scan turned off for itself is the session's again
RESET max_parallel_workers;
INSERT INTO items SELECT * FROM items WHERE id = 1;
SET synchronize_seqscans = on;
DO $$
BEGIN
	CREATE UNIQUE INDEX items_u ON items USING sift_col (id);
	RAISE EXCEPTION 'the duplicate was not found';
EXCEPTION WHEN unique_violation THEN
	NULL;
END $$;
SELECT current_setting('synchronize_seqscans') AS synchronize_seqscans;
SELECT count(*) AS leftover_indexes FROM pg_class WHERE relname = 'items_u';

DROP TABLE items, grp_tenant;
DROP FUNCTION items_match(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
