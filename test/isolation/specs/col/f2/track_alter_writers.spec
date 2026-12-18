# ALTER INDEX ... SET/RESET (track_changes) queues on the table behind active
# writers before locking the index. Two writers each update once, ALTER queues
# on facts blocked by both writers, each writer applies eight more updates and
# commits, and both enable and reset complete with forced and heap sums equal
# to 36.
# requires: col

setup
{
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE facts (id int PRIMARY KEY, amount int) WITH (autovacuum_enabled = false);
	INSERT INTO facts SELECT i, 0 FROM generate_series(1, 4096) i;
}

setup
{
	VACUUM FREEZE ANALYZE facts;
}

setup
{
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE INDEX facts_col ON facts USING sift_col (id, amount) WITH (track_changes = 'off');
}

teardown
{
	DROP TABLE facts;
}

session writer1
setup		{ SET application_name = 'track_w1'; }
step w1_start	{ BEGIN; UPDATE facts SET amount = amount + 1 WHERE id = 1; }
step w1_finish
{
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	UPDATE facts SET amount = amount + 1 WHERE id = 1;
	COMMIT;
}

session writer2
setup		{ SET application_name = 'track_w2'; }
step w2_start	{ BEGIN; UPDATE facts SET amount = amount + 1 WHERE id = 2; }
step w2_finish
{
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	UPDATE facts SET amount = amount + 1 WHERE id = 2;
	COMMIT;
}

session alterer
setup		{ SET application_name = 'track_alter'; SET lock_timeout = '30s'; }
step a_enable	{ ALTER INDEX facts_col SET (track_changes = 'id'); }
step a_reset	{ ALTER INDEX facts_col RESET (track_changes); }

session obs
step o_wait
{
	SELECT count(*) FILTER (WHERE l.relation = 'facts'::regclass) AS waiting_on_facts,
	       count(*) FILTER (WHERE l.relation <> 'facts'::regclass) AS waiting_on_other,
	       (SELECT count(*)
	          FROM pg_stat_activity aw
	         WHERE aw.datname = current_database()
	           AND aw.application_name IN ('track_w1', 'track_w2')
	           AND aw.pid = ANY(pg_blocking_pids(a.pid))) AS blocking_writers
	FROM pg_locks l
	JOIN pg_stat_activity a USING (pid)
	WHERE NOT l.granted
	  AND a.datname = current_database()
	  AND a.application_name = 'track_alter'
	GROUP BY a.pid;
}
step o_sums
{
	BEGIN;
	SET LOCAL sift.agg_force = on;
	SELECT sum(amount) AS forced_sum FROM facts;
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	SELECT sum(amount) AS heap_sum FROM facts;
	COMMIT;
}

permutation
	w1_start w2_start a_enable o_wait w1_finish w2_finish
	w1_start w2_start a_reset o_wait w1_finish w2_finish
	o_sums
