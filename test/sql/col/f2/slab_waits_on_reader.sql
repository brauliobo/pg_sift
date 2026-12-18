-- A young slab whose inserter a prepared transaction may still see waits on that horizon: the flush step reports the wait (deferred) instead of
-- finishing, so its job stays scheduled; once the transaction commits the same step flushes it. Every check prints t.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
SET sift.async_maintenance = off;

CREATE TABLE items (id int PRIMARY KEY, grp int, val int);
CREATE INDEX items_idx ON items USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
CREATE TABLE holder (id int);

BEGIN;
INSERT INTO holder VALUES (1);
PREPARE TRANSACTION 'slab_reader';
INSERT INTO items SELECT i, i % 8, i % 17 FROM generate_series(1, 128) i;

SELECT l0_slabs = 1 AS one_slab FROM sift.status('items_idx');
SELECT (sift._test_f2_claim_route('items_idx', 1, 0, NULL))[1] = 3 AS waiting_step_defers;
SELECT l0_slabs = 1 AS slab_kept FROM sift.status('items_idx');

COMMIT PREPARED 'slab_reader';
SELECT (sift._test_f2_claim_route('items_idx', 1, 0, NULL))[1] = 0 AS settled_step_done;
SELECT l0_slabs = 0 AS slab_flushed FROM sift.status('items_idx');
SELECT (SELECT (count(*), sum(val)) FROM items) = (SELECT (count(*), sum(i % 17)) FROM generate_series(1, 128) i) AS rows_match;
SELECT (SELECT (count(*), sum(val)) FROM items WHERE id BETWEEN 10 AND 90) =
	(SELECT (count(*), sum(i % 17)) FROM generate_series(10, 90) i) AS range_matches;

DROP TABLE items, holder;
DROP EXTENSION pg_sift_test, pg_sift;
