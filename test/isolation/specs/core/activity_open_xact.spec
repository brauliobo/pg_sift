# sift.activity in a transaction that began before the job it lists: the elapsed time is read from the clock, never below 0 (now() is the start of the transaction, before the
# worker claimed the job), and the rates and shares are not cut to a fixed precision (a tiny elapsed time overflowed numeric(8,2), a small sift.shared_cache_kb numeric(5,2)).
# The wait commits between its looks: one snapshot held over the whole wait (a DO block) keeps the horizon before the DELETE whenever a transaction of the cluster that began before
# the DELETE still runs as the wait starts, and the compaction waits for that horizon, so it would never be claimed.
# Format 2 only: the job the worker holds is the compaction that waits at sift.test_release_gate.
# requires: col gates

setup
{
	SET sift.async_maintenance = off;
	SET sift.test_create_format1 = off;
	CREATE TABLE ao_events (id int, grp int, amount int);
	CREATE INDEX ao_events_col ON ao_events USING sift_col (id, grp, amount);
	INSERT INTO ao_events SELECT i, i % 5, i FROM generate_series(1, 40000) i;
	DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET sift.test_release_gate = on', current_database()); END $$;
	CREATE PROCEDURE ao_wait_worker() LANGUAGE plpgsql AS $$
	BEGIN
		FOR i IN 1..600 LOOP
			EXIT WHEN EXISTS (SELECT 1 FROM sift.activity() WHERE kind = 'worker' AND relation = 'ao_events_col'::regclass);
			COMMIT;
			PERFORM pg_sleep(0.05);
		END LOOP;
	END $$;
}

teardown
{
	DO $$ BEGIN EXECUTE format('ALTER DATABASE %I RESET sift.test_release_gate', current_database()); END $$;
	DROP TABLE ao_events;
	DROP PROCEDURE ao_wait_worker();
}

session gate
step glock		{ SELECT pg_advisory_lock(20983, 6); }
step gwait		{ CALL ao_wait_worker(); }
step gunlock	{ SELECT pg_advisory_unlock(20983, 6); }

session writer
setup			{ SET sift.test_release_gate = off; SET sift.async_maintenance = on; }
step wdelete	{ DELETE FROM ao_events WHERE id % 2 = 0; }

session reader
setup			{ SET sift.test_release_gate = off; }
step rbegin		{ BEGIN; SELECT 1 AS began; }
step ractivity	{ SELECT count(*) AS workers, bool_and(elapsed_ms >= 0) AS elapsed_ok, bool_and(coalesce(throughput_mb_s, 0) >= 0) AS rate_ok FROM sift.activity() WHERE kind = 'worker' AND relation = 'ao_events_col'::regclass; }
step rsummary	{ SET LOCAL sift.shared_cache_kb = 1; SELECT count(*) AS summaries, bool_and(shm_limit_bytes = 1024) AS small_limit FROM sift.activity() WHERE kind = 'summary'; }
step rcommit	{ COMMIT; }

permutation glock rbegin wdelete gwait ractivity rsummary gunlock rcommit
