# A transaction that is still running deletes versions it inserted itself (an AFTER trigger updates the rows its statement just updated), and its parallel read puts those deletes in the
# pending buffer (the plan flushes the transaction's staged rows) before the versions are in a part a fold can find. A VACUUM of another session folds the buffer meanwhile: a delete whose
# row no part holds yet waits there while its deleter runs, so the transaction still sees each row once, and so does every snapshot after its commit.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_fr (k text PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL, pad int NOT NULL DEFAULT 0) WITH (autovacuum_enabled = off, fillfactor = 100);
	INSERT INTO iso_fr (k, tenant, amount) SELECT 'c' || i, i % 10, i FROM generate_series(1, 12000) i;
	CREATE INDEX iso_fr_c ON iso_fr USING sift_col (k, tenant, amount);
	ANALYZE iso_fr;
	CREATE FUNCTION iso_fr_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF pg_trigger_depth() = 1 AND NEW.amount % 7 = 0 THEN UPDATE iso_fr SET pad = pad + 1 WHERE k = NEW.k; END IF; RETURN NULL; END $$;
	CREATE TRIGGER iso_fr_t AFTER UPDATE ON iso_fr FOR EACH ROW EXECUTE FUNCTION iso_fr_trg();
	CREATE FUNCTION iso_fr_same(OUT same bool) LANGUAGE plpgsql AS $$
	DECLARE sift_rows text; heap_rows text;
	BEGIN
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		SELECT count(*) || ':' || sum(amount) || ':' || sum(tenant) INTO sift_rows FROM iso_fr;
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('sift.enable_col_scan', 'off', true);
		SELECT count(*) || ':' || sum(amount) || ':' || sum(tenant) INTO heap_rows FROM iso_fr;
		same := sift_rows = heap_rows;
	END $$;
	CREATE FUNCTION iso_fr_par_read(OUT n bigint) LANGUAGE plpgsql AS $$
	BEGIN
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		PERFORM set_config('max_parallel_workers_per_gather', '2', true);
		PERFORM set_config('parallel_setup_cost', '0', true);
		PERFORM set_config('parallel_tuple_cost', '0', true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
		SELECT count(*) INTO n FROM iso_fr;
	END $$;
}

teardown
{
	DROP TABLE iso_fr;
	DROP FUNCTION iso_fr_same();
	DROP FUNCTION iso_fr_par_read();
	DROP FUNCTION iso_fr_trg();
}

session s1
step s1one	{ UPDATE iso_fr SET amount = amount + 494 WHERE k = 'c7701'; }
step s1begin	{ BEGIN; }
step s1write	{ UPDATE iso_fr SET pad = pad + 1 WHERE k BETWEEN 'c11815' AND 'c11875';
		  UPDATE iso_fr SET amount = amount + 1 WHERE k BETWEEN 'c8972' AND 'c9032'; }
step s1parread	{ SELECT n > 0 AS read FROM iso_fr_par_read(); }
step s1same	{ SELECT * FROM iso_fr_same(); }
step s1commit	{ COMMIT; }

session s2
step s2vacuum	{ VACUUM iso_fr; }
step s2same	{ SELECT * FROM iso_fr_same(); }

permutation s1one s1begin s1write s1parread s2vacuum s1same s1commit s2same
