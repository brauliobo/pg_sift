# The parallel aggregate of a Format 2 index trusts a sealed part without the heap only as the serial one does: when the index heard every delete the snapshot sees and the inserters of the
# part are older than its xmin. With track_changes off an UPDATE or a MERGE leaves the old versions in a sealed part with no deletion vector (iso_pv); a REINDEX in a transaction whose snapshot is older
# than a committed insert seals a part with the rows of that insert (iso_pr). In both the workers give the rows of the heap plan.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_pv (id int PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = off, fillfactor = 100);
	INSERT INTO iso_pv SELECT i, i % 10, i FROM generate_series(1, 20000) i;
	CREATE INDEX iso_pv_c ON iso_pv USING sift_col (id, tenant, amount) WITH (track_changes = 'ctid');
	CREATE TABLE iso_pr (id int PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = off, fillfactor = 100);
	INSERT INTO iso_pr SELECT i, i % 10, i FROM generate_series(1, 20000) i;
	CREATE INDEX iso_pr_c ON iso_pr USING sift_col (id, tenant, amount);
	ANALYZE iso_pr;
	CREATE FUNCTION iso_pv_rows(t text, par bool, OUT answer text) LANGUAGE plpgsql AS $$
	DECLARE l text; workers bool := false; q text := format('SELECT tenant, count(*) n, sum(amount) s FROM %I GROUP BY 1', t);
	BEGIN
		PERFORM set_config('sift.enable_agg', 'on', true);
		PERFORM set_config('sift.agg_force', 'on', true);
		PERFORM set_config('sift.enable_col_scan', 'on', true);
		PERFORM set_config('max_parallel_workers_per_gather', CASE WHEN par THEN '2' ELSE '0' END, true);
		PERFORM set_config('parallel_setup_cost', '0', true);
		PERFORM set_config('parallel_tuple_cost', '0', true);
		PERFORM set_config('min_parallel_table_scan_size', '0', true);
		PERFORM set_config('min_parallel_index_scan_size', '0', true);
		FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
			workers := workers OR l ~ 'Workers Planned: ';
		END LOOP;
		IF workers <> par THEN
			RAISE EXCEPTION 'the plan has % workers', CASE WHEN workers THEN 'its' ELSE 'no' END;
		END IF;
		EXECUTE format('SELECT string_agg(tenant || '':'' || n || '':'' || s, '' '' ORDER BY tenant) FROM (%s) g', q) INTO answer;
	END $$;
	CREATE FUNCTION iso_pv_same(t text, OUT same bool) LANGUAGE plpgsql AS $$
	DECLARE heap text;
	BEGIN
		PERFORM set_config('sift.enable_agg', 'off', true);
		EXECUTE format('SELECT string_agg(tenant || '':'' || n || '':'' || s, '' '' ORDER BY tenant) FROM (SELECT tenant, count(*) n, sum(amount) s FROM %I GROUP BY 1) g', t) INTO heap;
		same := (SELECT answer FROM iso_pv_rows(t, true)) = heap AND (SELECT answer FROM iso_pv_rows(t, false)) = heap;
	END $$;
}
setup		{ VACUUM (FREEZE, ANALYZE) iso_pv; }

teardown
{
	DROP FUNCTION iso_pv_same(text);
	DROP FUNCTION iso_pv_rows(text, bool);
	DROP TABLE iso_pv, iso_pr;
}

session s1
step s1untrack	{ ALTER INDEX iso_pv_c SET (track_changes = 'off'); }
step s1update	{ UPDATE iso_pv SET tenant = (tenant + 1) % 10 WHERE tenant = 8; }
step s1merge	{ MERGE INTO iso_pv USING generate_series(2157, 2857) s(i) ON iso_pv.id = s.i WHEN MATCHED AND s.i % 3 = 0 THEN DELETE WHEN MATCHED THEN UPDATE SET amount = iso_pv.amount + 390
		  WHEN NOT MATCHED THEN INSERT (id, tenant, amount) VALUES (s.i, s.i % 10, s.i); }
step s1same_pv	{ SELECT * FROM iso_pv_same('iso_pv'); }
step s1rr	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_pr WHERE tenant = 2; }
step s1ser	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM iso_pr WHERE tenant = 2; }
step s1reindex	{ REINDEX INDEX iso_pr_c; }
step s1same_pr	{ SELECT * FROM iso_pv_same('iso_pr'); }
step s1end	{ COMMIT; }

session s2
step s2insert	{ INSERT INTO iso_pr SELECT i, i % 10, i FROM generate_series(40000050, 40000090) i ON CONFLICT DO NOTHING; }

# the index heard no delete: the old versions of the updated rows are in a sealed part with no deletion vector
permutation s1untrack s1update s1same_pv
# the same for the rows a MERGE deleted and updated
permutation s1untrack s1merge s1same_pv
# the rows of a committed insert the snapshot does not see are in the sealed part the REINDEX wrote
permutation s1rr s2insert s1reindex s1same_pr s1end
permutation s1ser s2insert s1reindex s1same_pr s1end
