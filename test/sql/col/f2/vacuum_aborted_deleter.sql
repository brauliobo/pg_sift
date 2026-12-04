-- A VACUUM asks the heap about a row whose deleter in the deletion vector aborted: the row was alive again, a later delete the index was not told of (track_changes = 'off') ended it,
-- and VACUUM removes it from the index before the heap reclaims the tuple and marks the page all-visible. Kept as dead by the aborted delete, the row came back, and twice once a new row
-- took its address.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE events (id int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i FROM generate_series(1, 2000) i;
CREATE INDEX events_c ON events USING sift_col (id, amount) WITH (track_changes = 'off');
VACUUM (FREEZE) events;
-- 64 rows of the first page marked dead by a transaction that rolls back (enough for one write of the vector)
BEGIN;
SELECT sift._test_f2_delete('events_c', part_id, NULL, 0, 0, 64, 1, -1) FROM sift.parts('events_c');
ROLLBACK;
SELECT sum(g.ndead) AS marked, bool_and(g.unsettled) AS unsettled FROM sift.parts('events_c') p, sift._test_f2_dv('events_c', p.part_id, NULL, p.part_gen) g;
DELETE FROM events WHERE ctid = ANY (ARRAY['(0,1)', '(0,2)', '(0,3)', '(0,4)', '(0,5)']::tid[]);
VACUUM events;
INSERT INTO events VALUES (-1, 0), (-2, 0);
CREATE FUNCTION chk(what text, OUT test text, OUT same_as_heap bool) LANGUAGE plpgsql AS $$
DECLARE a text; o text;
BEGIN
	test := what;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) || '/' || sum(amount) INTO a FROM events;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	SELECT count(*) || '/' || sum(amount) INTO o FROM events;
	same_as_heap := a = o;
END $$;
SELECT * FROM chk('vacuumed, addresses reused');
SELECT sift.col_verify('events_c', true) IS NOT NULL AS verified;
DROP TABLE events;
DROP FUNCTION chk;
DROP EXTENSION pg_sift_test;
