# requires: tam
setup
{
	SET sift.async_maintenance = off;
	CREATE TABLE events (id int PRIMARY KEY, kind int, amount int, active bool)
		USING sift_table WITH (autovacuum_enabled = off);
	SELECT sift.table_set_option('events', 'preagg', 'off');
	INSERT INTO events SELECT i, 0, 10, i % 2 = 0 FROM generate_series(1, 16384) i;

	CREATE FUNCTION events_totals() RETURNS text LANGUAGE sql
	SET sift.agg_force = on SET max_parallel_workers_per_gather = 0 AS $$
		SELECT string_agg(g::text, ',' ORDER BY kind)
		FROM (SELECT kind, count(*), sum(amount) FROM events WHERE active GROUP BY kind) g
	$$;
}

teardown { DROP FUNCTION events_totals(); DROP TABLE events; }

session reader
setup { SET sift.async_maintenance = off; }
step warm { VACUUM (FREEZE, ANALYZE) events; }
step make_part   { CREATE INDEX events_summary ON events USING sift_preagg (kind) INCLUDE (amount) WHERE active; }
step make_global { CREATE INDEX events_summary ON events USING sift_preagg (kind) INCLUDE (amount) WITH (granularity = 'global') WHERE active; }
step r_begin { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step r_totals { SELECT events_totals(); }
step r_commit { COMMIT; }

session writer
setup { SET sift.async_maintenance = off; }
step w_begin  { BEGIN; }
step w_insert { INSERT INTO events VALUES (16385, 1, 20, true); }
step w_update { UPDATE events SET kind = 1, amount = id * 10 + 10, active = id <> 4 WHERE id IN (2, 3, 4); }
step w_delete { DELETE FROM events WHERE id = 6; }
step w_totals { SELECT events_totals(); }
step w_commit { COMMIT; }
step w_rollback { ROLLBACK; }

permutation warm make_part   r_begin r_totals w_begin w_insert w_update w_delete w_totals r_totals w_commit   r_totals r_commit r_totals
permutation warm make_part   r_begin r_totals w_begin w_insert w_update w_delete w_totals r_totals w_rollback r_totals r_commit r_totals
permutation warm make_global r_begin r_totals w_begin w_insert w_update w_delete w_totals r_totals w_commit   r_totals r_commit r_totals
permutation warm make_global r_begin r_totals w_begin w_insert w_update w_delete w_totals r_totals w_rollback r_totals r_commit r_totals
