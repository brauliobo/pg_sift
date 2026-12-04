# A transaction with its constraints deferred writes a tracked sift_col index: a bulk INSERT that the index stages and flushes inside the transaction, then a savepoint that updates and
# deletes rows and is rolled back, then a second one that is kept. The deferred foreign key and unique constraint are checked at COMMIT: when they hold, every plan (the heap, the scan
# forced, the index scan) answers the same rows; when the check of either fails (the foreign key, then the unique constraint, each alone), the COMMIT is an error and the index answers
# the rows of before, as the heap does. A reader in another session sees nothing of the open transaction, and the check of the index finds nothing.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE iso_dcs_dim (id int PRIMARY KEY);
	INSERT INTO iso_dcs_dim SELECT i FROM generate_series(1, 20) i;
	CREATE TABLE iso_dcs (id int PRIMARY KEY, dim_a_id int NOT NULL REFERENCES iso_dcs_dim DEFERRABLE INITIALLY IMMEDIATE, label text NOT NULL, amount int NOT NULL,
		CONSTRAINT iso_dcs_label UNIQUE (label) DEFERRABLE INITIALLY IMMEDIATE) WITH (autovacuum_enabled = off);
	INSERT INTO iso_dcs SELECT i, 1 + i % 20, 'l' || i, i FROM generate_series(1, 4000) i;
	CREATE INDEX iso_dcs_c ON iso_dcs USING sift_col (id, dim_a_id, label, amount) WITH (track_changes = 'id');
	-- the answers of three plans of the same queries: the heap, the scan, the index scan
	CREATE FUNCTION iso_dcs_q(mode text) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE r text := ''; x text; q text;
	BEGIN
		PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		IF mode = 'heap' THEN
			PERFORM set_config('sift.enable_agg', 'off', true);
			PERFORM set_config('sift.enable_col_scan', 'off', true);
			PERFORM set_config('enable_indexscan', 'off', true);
			PERFORM set_config('enable_indexonlyscan', 'off', true);
			PERFORM set_config('enable_bitmapscan', 'off', true);
		ELSIF mode = 'scan' THEN
			PERFORM set_config('sift.enable_agg', 'on', true);
			PERFORM set_config('sift.agg_force', 'on', true);
			PERFORM set_config('sift.enable_col_scan', 'on', true);
		ELSE
			PERFORM set_config('sift.enable_agg', 'off', true);
			PERFORM set_config('enable_seqscan', 'off', true);
			PERFORM set_config('enable_bitmapscan', 'off', true);
		END IF;
		FOREACH q IN ARRAY ARRAY['SELECT dim_a_id, count(*), sum(amount) FROM iso_dcs GROUP BY 1 ORDER BY 1',
								 'SELECT id, dim_a_id, label, amount FROM iso_dcs WHERE id IN (7, 8, 100, 3999, 4001, 4500, 9000) ORDER BY 1'] LOOP
			EXECUTE format('SELECT coalesce(string_agg(t::text, '';'' ORDER BY t::text), ''none'') FROM (' || q || ') t') INTO x;
			r := r || x || '|';
		END LOOP;
		RETURN r;
	END $$;
	CREATE FUNCTION iso_dcs_same(OUT rows bigint, OUT amount bigint, OUT scan text, OUT index_scan text) LANGUAGE plpgsql AS $$
	DECLARE h text := iso_dcs_q('heap');
	BEGIN
		SELECT count(*), sum(t.amount) INTO rows, amount FROM iso_dcs t;
		scan := CASE WHEN iso_dcs_q('scan') = h THEN 'agrees' ELSE 'DIFFERS' END;
		index_scan := CASE WHEN iso_dcs_q('index') = h THEN 'agrees' ELSE 'DIFFERS' END;
	END $$;
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_dcs;
}

teardown
{
	DROP TABLE iso_dcs, iso_dcs_dim;
	DROP FUNCTION iso_dcs_same(), iso_dcs_q(text);
}

session w
step wbegin	{
	BEGIN;
	SET CONSTRAINTS ALL DEFERRED;
	INSERT INTO iso_dcs SELECT i, 1 + i % 20, 'l' || i, i FROM generate_series(4001, 9000) i;
	UPDATE iso_dcs SET amount = amount + 1000 WHERE id % 50 = 0;
}
step wsp	{
	SAVEPOINT a;
	UPDATE iso_dcs SET amount = -1, label = 'gone' || id WHERE id BETWEEN 1 AND 300;
	DELETE FROM iso_dcs WHERE id BETWEEN 4400 AND 4600;
	ROLLBACK TO a;
	SAVEPOINT b;
	UPDATE iso_dcs SET amount = amount * 2 WHERE id % 97 = 0;
	DELETE FROM iso_dcs WHERE id BETWEEN 8000 AND 8099;
	RELEASE b;
}
step wbadfk	{ UPDATE iso_dcs SET dim_a_id = 99 WHERE id = 7; }
step wbaduq	{ UPDATE iso_dcs SET label = 'l100' WHERE id = 8; }
step wfix	{ UPDATE iso_dcs SET dim_a_id = 1 WHERE id = 7; UPDATE iso_dcs SET label = 'l8' WHERE id = 8; }
step wsame	{ SELECT * FROM iso_dcs_same(); }
step wcommit	{ COMMIT; }

session r
step rsame	{ SELECT * FROM iso_dcs_same(); }
step rcheck	{ SELECT count(*) AS problems FROM sift.check('iso_dcs_c', true); }

# the deferred constraints hold at COMMIT
permutation wbegin wsp wbadfk wbaduq wfix wsame rsame wcommit rsame rcheck
# the deferred foreign key fails at COMMIT: the transaction is rolled back with its flushed rows
permutation wbegin wsp wbadfk wsame rsame wcommit rsame rcheck
# the deferred unique constraint fails at COMMIT, the same way
permutation wbegin wsp wbaduq wsame wcommit rsame rcheck
