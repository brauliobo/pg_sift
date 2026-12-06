# pk_strip must not trust a UNIQUE/PRIMARY KEY index with indcheckxmin=true before its xmin precedes TransactionXmin.
# requires: tam
setup
{
	CREATE TABLE pk_other (id int);
	CREATE TABLE pk_e (id int NOT NULL, k int) WITH (autovacuum_enabled = off, fillfactor = 50);
	INSERT INTO pk_e VALUES (1, 10), (2, 20);
	CREATE INDEX pk_e_k ON pk_e (k);
	CREATE TABLE pk_at (id int, eid int NOT NULL) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO pk_at SELECT g, 1 FROM generate_series(1, 2000) g;
	ANALYZE pk_at;
	CREATE FUNCTION pk_e_stripped() RETURNS bool LANGUAGE plpgsql AS $$
	DECLARE l text; has_lookup bool := false;
	BEGIN
		FOR l IN EXPLAIN (COSTS OFF) SELECT count(*) FROM pk_at a JOIN pk_e e ON e.id = a.eid LOOP
			IF l ~ 'Lookup Joins: e' THEN has_lookup := true; END IF;
		END LOOP;
		RETURN NOT has_lookup;
	END $$;
}

teardown
{
	DROP FUNCTION pk_e_stripped();
	DROP TABLE pk_at, pk_e, pk_other;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; SET seq_page_cost = 1000; SET random_page_cost = 1000; }
step s1_snap { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM pk_other; }
step s1_check { SELECT pk_e_stripped() AS stripped, (SELECT count(*) FROM pk_at a JOIN pk_e e ON e.id = a.eid) AS n; }
step s1_commit { COMMIT; }

session s2
setup { SET max_parallel_workers_per_gather = 0; SET seq_page_cost = 1000; SET random_page_cost = 1000; }
step s2_upd { UPDATE pk_e SET id = 3 WHERE k = 20; }
step s2_uk { CREATE UNIQUE INDEX pk_e_uk ON pk_e (id); }
step s2_pk { ALTER TABLE pk_e ADD CONSTRAINT pk_e_pk PRIMARY KEY USING INDEX pk_e_uk; }
step s2_checkxmin { SELECT indcheckxmin FROM pg_index WHERE indexrelid = 'pk_e_pk'::regclass; }
step s2_fk { ALTER TABLE pk_at ADD CONSTRAINT pk_at_fk FOREIGN KEY (eid) REFERENCES pk_e (id); }
step s2_check { BEGIN; SELECT count(*) FROM pk_other; SELECT pk_e_stripped() AS stripped, (SELECT count(*) FROM pk_at a JOIN pk_e e ON e.id = a.eid) AS n; COMMIT; }

permutation s1_snap s2_upd s2_uk s2_pk s2_checkxmin s2_fk s1_check s1_commit s2_check
