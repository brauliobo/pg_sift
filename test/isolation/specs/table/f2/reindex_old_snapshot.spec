# An index of a sift_table rebuilt while a snapshot older than a committed delete and update is open (REINDEX in that transaction or in another, CLUSTER) holds the versions the snapshot
# still sees, as PostgreSQL's rebuild of a heap index does: REINDEX never marks the index unusable to the older snapshot (indcheckxmin), so its index scans give the rows of its sequential
# scan. The primary key is rebuilt with the replaced versions of the updated rows beside their new ones, which are not duplicates of each other.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_ri (id int PRIMARY KEY, k int NOT NULL, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_ri SELECT g, g, g % 7 FROM generate_series(1, 4000) g;
	CREATE INDEX iso_ri_k ON iso_ri (k);
	CREATE TABLE iso_ri_other (x int);
	CREATE FUNCTION iso_ri_rows(q text, by_index bool, OUT answer text) LANGUAGE plpgsql AS $$
	DECLARE l text; plan text := '';
	BEGIN
		PERFORM set_config('sift.enable_agg', 'off', true);
		PERFORM set_config('enable_seqscan', CASE WHEN by_index THEN 'off' ELSE 'on' END, true);
		PERFORM set_config('enable_indexscan', CASE WHEN by_index THEN 'on' ELSE 'off' END, true);
		PERFORM set_config('enable_bitmapscan', CASE WHEN by_index THEN 'on' ELSE 'off' END, true);
		FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
			plan := plan || l;
		END LOOP;
		IF (plan ~ 'iso_ri_(k|pkey)') <> by_index THEN
			RAISE EXCEPTION 'the plan reads % index: %', CASE WHEN by_index THEN 'no' ELSE 'an' END, plan;
		END IF;
		EXECUTE q INTO answer;
	END $$;
	CREATE FUNCTION iso_ri_same(OUT same bool) LANGUAGE plpgsql AS $$
	DECLARE q text;
	BEGIN
		same := true;
		FOREACH q IN ARRAY ARRAY['SELECT count(*) || '':'' || sum(v) FROM iso_ri WHERE k BETWEEN 100 AND 3900', 'SELECT count(*) || '':'' || sum(v) FROM iso_ri WHERE id BETWEEN 50 AND 3950'] LOOP
			same := same AND (SELECT answer FROM iso_ri_rows(q, true)) = (SELECT answer FROM iso_ri_rows(q, false));
		END LOOP;
	END $$;
}
setup		{ VACUUM (FREEZE, ANALYZE) iso_ri; }

teardown
{
	DROP FUNCTION iso_ri_same();
	DROP FUNCTION iso_ri_rows(text, bool);
	DROP TABLE iso_ri, iso_ri_other;
}

session s1
step s1rr	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_ri_other; }
step s1ser	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM iso_ri_other; }
step s1reindex	{ REINDEX TABLE iso_ri; }
step s1same	{ SELECT * FROM iso_ri_same(); }
step s1end	{ COMMIT; }

session s2
step s2write	{ DELETE FROM iso_ri WHERE id % 3 = 0; UPDATE iso_ri SET v = v + 10 WHERE id % 5 = 0; }
step s2reindex	{ REINDEX TABLE iso_ri; }
step s2cluster	{ CLUSTER iso_ri USING iso_ri_k; }
step s2same	{ SELECT * FROM iso_ri_same(); }

permutation s1rr s2write s1reindex s1same s1end s2same
permutation s1ser s2write s1reindex s1same s1end s2same
permutation s1rr s2write s2reindex s1same s1end s2same
permutation s1rr s2write s2cluster s1same s1end s2same
