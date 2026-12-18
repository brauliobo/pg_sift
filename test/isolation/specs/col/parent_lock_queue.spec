# An ordinary CREATE INDEX of a connected sift_col index queues behind a
# waiting AccessExclusive lock on the parent table: a reader holds the parent,
# a LOCK TABLE waits for it, and the connected index build queues behind that
# request. When the reader commits, the lock completes and the build produces
# an index that verifies.
# requires: col

setup
{
	CREATE TABLE dims (dim_pk int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
	INSERT INTO dims SELECT g, 'l' || g FROM generate_series(1, 200) g;
	CREATE INDEX dims_c ON dims USING sift_col (dim_pk, label);
	CREATE TABLE facts (id int, dim_ref int) WITH (autovacuum_enabled = false);
	INSERT INTO facts SELECT g, 1 + g % 200 FROM generate_series(1, 5000) g;
}

teardown
{
	DROP TABLE facts, dims;
}

session reader
setup		{ LOAD 'pg_sift'; }
step r_hold	{ BEGIN; SELECT count(*) FROM dims; }
step r_waiters
{
	SELECT a.application_name, count(*) AS ungranted_dims_locks
	FROM pg_locks l
	JOIN pg_stat_activity a USING (pid)
	WHERE l.relation = 'dims'::regclass
	  AND NOT l.granted
	  AND a.datname = current_database()
	  AND a.application_name IN ('locker', 'build')
	GROUP BY a.application_name
	ORDER BY a.application_name;
}
step r_commit	{ COMMIT; }
step r_verify	{ SELECT sift.verify('facts_c', true); }

session locker
setup		{ SET application_name = 'locker'; }
step l_lock	{ BEGIN; LOCK TABLE dims IN ACCESS EXCLUSIVE MODE; COMMIT; }

session build
setup		{ SET application_name = 'build'; }
step b_create	{ CREATE INDEX facts_c ON facts USING sift_col (id, dim_ref) WITH (connect = 'dim_ref -> dims(dim_pk)'); }

permutation r_hold l_lock b_create r_waiters r_commit r_verify
