-- Draining the last queued P0 maintenance request clears the pacer starvation mark so lower-tier steps stop yielding on stale starvation, while keeping end-to-end indexed query parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = on;

CREATE FUNCTION completed_by(n int8, seconds int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	stop timestamptz := clock_timestamp() + make_interval(secs => seconds);
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF (SELECT completed FROM sift._test_maint_stats()) >= n THEN RETURN true; END IF;
		PERFORM pg_sleep(0.02);
	END LOOP;
	RETURN false;
END $$;

CREATE TABLE ms_clear (id int PRIMARY KEY, v int NOT NULL);
INSERT INTO ms_clear SELECT g, g % 17 FROM generate_series(1, 2048) g;
CREATE INDEX ms_clear_col ON ms_clear USING sift_col (id, v)
	WITH (key_order = 'id', track_changes = 'id');
ANALYZE ms_clear;

UPDATE ms_clear SET id = id + 2048, v = v + 1 WHERE id <= 512;

-- Wait for any queued maintenance work (from earlier tests or the UPDATE above) to settle before stamping P0 starvation.
SELECT completed + pending AS settle_target FROM sift._test_maint_stats() \gset
SELECT completed_by(:settle_target, 30) AS queue_settled;

-- Stamp P0 starvation at the current timestamp and confirm a tier-1 step yields while P0 is starved.
SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8);
SELECT sift._test_maint_step_spent(1, 8, 1048576) AS yields_while_starved;

-- Enqueue a lower-tier compaction, then a P0 slab flush that is served before it; claiming the last queued P0 request
-- clears the starvation mark immediately.
SELECT sift._test_maint_enqueue('ms_clear_col', 11) IN ('queued', 'coalesced', 'upgraded') AS lower_enqueued;
SELECT sift._test_maint_enqueue('ms_clear_col', 1) IN ('queued', 'coalesced', 'upgraded') AS p0_enqueued;
CREATE FUNCTION p0_drained_by(rel regclass, seconds int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	stop timestamptz := clock_timestamp() + make_interval(secs => seconds);
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF NOT EXISTS (
			SELECT 1 FROM sift_internal.maint_queue()
			WHERE relation = rel AND pool = 'fast'
		) THEN
			RETURN true;
		END IF;
		PERFORM pg_sleep(0.02);
	END LOOP;
	RETURN false;
END $$;
SELECT p0_drained_by('ms_clear_col', 30) AS p0_drained;
SELECT sift._test_maint_step_spent(1, 8, 1048576) AS yields_after_drain;

-- End-to-end parity between indexed scan and heap scan after tracked updates and background flush.
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET sift.enable_agg = off;
CREATE TEMP TABLE ms_indexed AS SELECT id, v FROM ms_clear WHERE v >= 0 ORDER BY id, v;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE ms_heap AS SELECT id, v FROM ms_clear WHERE v >= 0 ORDER BY id, v;
RESET sift.enable_col_scan;
RESET sift.enable_agg;

SELECT (SELECT count(*) FROM ms_indexed) AS indexed_rows,
	(SELECT count(*) FROM ms_heap) AS heap_rows,
	(SELECT count(*) FROM ((TABLE ms_indexed EXCEPT ALL TABLE ms_heap) UNION ALL (TABLE ms_heap EXCEPT ALL TABLE ms_indexed)) d) AS diff_rows;
SELECT count(*) AS check_issues FROM sift.check('ms_clear_col', true);

-- Deterministic P0 starvation check with async maintenance paused (no sleeps).
SET sift.async_maintenance = off;
SELECT sift._test_pacer_starve(0, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8);
SELECT sift._test_pacer_yield(1, ((extract(epoch FROM clock_timestamp()) - 946684800) * 1e6)::int8) AS p1_yields_with_starved_p0;
SELECT sift._test_maint_step_spent(1, 8, 1048576) AS step_yields_with_starved_p0;

SELECT sift._test_pacer_reset();
DROP TABLE ms_indexed, ms_heap, ms_clear;
DROP FUNCTION completed_by(int8, int), p0_drained_by(regclass, int);
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
