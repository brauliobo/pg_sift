# Column deltas of a sift_table written by 70 nested subtransactions, more than the 64 subtransaction ids a backend caches (the cache overflows and readers look the ids up in
# pg_subtrans), then a savepoint rolled back and the transaction prepared. A REPEATABLE READ and a SERIALIZABLE reader that took their snapshots before see none of it through
# COMMIT PREPARED and a VACUUM; a new statement sees the committed levels and not the rolled back one, every updated row keeps its address (a column delta, not a new version),
# and the check of the table finds nothing. ROLLBACK PREPARED leaves the rows as they were.
# Needs max_prepared_transactions > 0 (scripts/pgtest.sh sets it).
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_sxo (id int PRIMARY KEY, a int, b int, k text) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_sxo SELECT i, i % 10, 0, 'row ' || i FROM generate_series(1, 4000) i;
	CREATE TABLE iso_sxo_addr AS SELECT id, ctid::text AS addr FROM iso_sxo WHERE false;
	-- nest(n): n nested subtransactions, each updates the column b of the row 10 * level and stays open until the deeper ones end
	CREATE FUNCTION iso_sxo_nest(n int) RETURNS int LANGUAGE plpgsql AS $$
	BEGIN
		UPDATE iso_sxo SET b = b + 1 WHERE id = 10 * n;
		IF n > 1 THEN RETURN 1 + iso_sxo_nest(n - 1); END IF;
		RETURN 1;
	EXCEPTION WHEN raise_exception THEN RAISE;
	END $$;
}

setup
{
	SELECT busy FROM sift.table_maintain('iso_sxo');
}

setup
{
	INSERT INTO iso_sxo_addr SELECT id, ctid::text FROM iso_sxo;
}

teardown
{
	DROP TABLE iso_sxo, iso_sxo_addr;
	DROP FUNCTION iso_sxo_nest(int);
}

session w
step wbegin	{ BEGIN; SELECT iso_sxo_nest(70) AS levels; }
step wover	{ SELECT s.subxact_overflowed AS overflowed FROM pg_stat_get_backend_idset() i, pg_stat_get_backend_subxact(i) s WHERE pg_stat_get_backend_pid(i) = pg_backend_pid(); }
step wsp	{ SAVEPOINT x; UPDATE iso_sxo SET b = b + 100 WHERE id BETWEEN 1001 AND 1100; }
step wrb	{ ROLLBACK TO x; }
step wprep	{ PREPARE TRANSACTION 'iso_sxo_2pc'; }

session rr
step rrbegin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) AS n, sum(b) AS sb FROM iso_sxo; }
step rrread	{ SELECT count(*) AS n, sum(b) AS sb, sum(b) FILTER (WHERE id % 10 = 0) AS s10 FROM iso_sxo; }
step rrend	{ COMMIT; }

session sr
step srbegin	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) AS n, sum(b) AS sb FROM iso_sxo; }
step srread	{ SELECT id, b FROM iso_sxo WHERE id IN (10, 350, 700, 1050) ORDER BY id; }
step srend	{ COMMIT; }

session m
step mcommit	{ COMMIT PREPARED 'iso_sxo_2pc'; }
step mrollback	{ ROLLBACK PREPARED 'iso_sxo_2pc'; }
step mvacuum	{ VACUUM iso_sxo; }
step mread	{ SELECT count(*) AS n, sum(b) AS sb, count(*) FILTER (WHERE b = 1) AS ones, count(*) FILTER (WHERE b >= 100) AS rolled_back FROM iso_sxo; }
step maddr	{ SELECT count(*) AS moved FROM iso_sxo t JOIN iso_sxo_addr o USING (id) WHERE t.ctid::text <> o.addr; }
step mcheck	{ SELECT count(*) AS problems FROM sift.check('iso_sxo'::regclass, true); }
step mpending	{ SELECT count(*) AS prepared FROM pg_prepared_xacts WHERE gid = 'iso_sxo_2pc'; }

permutation rrbegin srbegin wbegin wover wsp wrb wprep mpending rrread srread mcommit mvacuum rrread srread mread maddr rrend srend mvacuum mread mcheck
permutation rrbegin wbegin wsp wrb wprep mvacuum rrread mrollback mpending rrread rrend mread maddr mcheck
