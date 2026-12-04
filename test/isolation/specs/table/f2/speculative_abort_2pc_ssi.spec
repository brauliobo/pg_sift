# An INSERT .. ON CONFLICT whose speculative insertion loses its race withdraws the row: the withdrawal is dead to every snapshot (FrozenTransactionId), and the end of the transaction, a commit or
# a PREPARE, does not make it a delete of the transaction. The upsert waits on an advisory lock inside the expression of a unique index that comes before the primary key, then reads the
# table, which flushes its staged row to the L0 of the table: the other session has inserted the key and committed meanwhile, so the upsert withdraws a flushed row (a delete of the stage,
# not a cancel of its insert) and does nothing. Its transaction is prepared. An insert of the same value of the unique index checks the withdrawn row with a dirty snapshot: dead, it does not
# wait for the prepared transaction; a withdrawal ended by it would be a row that transaction is still inserting. A serializable reader sees the one row before and after COMMIT PREPARED.
# Needs max_prepared_transactions > 0 (scripts/pgtest.sh sets it).
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE FUNCTION iso_spa_slow(v int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$
	BEGIN
		IF current_setting('iso_spa.gate', true) = 'on' THEN
			PERFORM pg_advisory_xact_lock(82042);
			PERFORM count(*) FROM iso_spa;
		END IF;
		RETURN v;
	END $$;
	CREATE TABLE iso_spa (id int NOT NULL, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	CREATE UNIQUE INDEX iso_spa_slow ON iso_spa (iso_spa_slow(v));
	ALTER TABLE iso_spa ADD PRIMARY KEY (id);
	INSERT INTO iso_spa SELECT g, g FROM generate_series(1, 100) g;
}

teardown
{
	DROP TABLE iso_spa;
	DROP FUNCTION iso_spa_slow(int);
}

session s1
setup		{ SET iso_spa.gate = on; }
step s1up	{ BEGIN; INSERT INTO iso_spa VALUES (500, 4242) ON CONFLICT (id) DO NOTHING; }
step s1prep	{ PREPARE TRANSACTION 'iso_spa'; }
step s1cp	{ COMMIT PREPARED 'iso_spa'; }

session s2
setup		{ SET lock_timeout = '2s'; }
step s2ins	{ INSERT INTO iso_spa VALUES (500, 501); }
step s2same	{ INSERT INTO iso_spa VALUES (600, 4242); }

session s3
step s3hold	{ SELECT pg_advisory_lock(82042); }
step s3go	{ SELECT pg_advisory_unlock(82042); }

session s4
setup		{ SET default_transaction_isolation = 'serializable'; SET max_parallel_workers_per_gather = 0; }
step s4b	{ BEGIN; SELECT count(*), sum(v) FROM iso_spa WHERE id >= 500; }
step s4r	{ SELECT count(*), sum(v) FROM iso_spa WHERE id >= 500; }
step s4c	{ COMMIT; }
step s4after	{ SELECT id, v FROM iso_spa WHERE id >= 500 ORDER BY id; }

permutation s3hold s1up s2ins s3go s1prep s4b s2same s1cp s4r s4c s4after
