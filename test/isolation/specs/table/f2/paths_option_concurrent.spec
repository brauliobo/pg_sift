# table_set_option(..., 'paths', ...) and table_reset_option(..., 'paths') take AccessExclusiveLock on the table so a concurrent INSERT
# waits until commit or rollback and never appends an old-layout L0 slab batch after slabs were flushed.
# requires: tam

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_paths (id int, doc jsonb) USING sift_table WITH (autovacuum_enabled = false);
	SELECT sift.table_set_option('iso_paths', 'paths', 'doc.a int4');
	INSERT INTO iso_paths SELECT i, jsonb_build_object('a', i, 'b', 'v' || i) FROM generate_series(1, 5) i;
}

teardown
{
	DROP TABLE iso_paths;
}

session s1
step s1_set		{ BEGIN; SELECT sift.table_set_option('iso_paths', 'paths', 'doc.a int4, doc.b text'); }
step s1_reset	{ BEGIN; SELECT sift.table_reset_option('iso_paths', 'paths'); }
step s1_commit	{ COMMIT; }
step s1_abort	{ ROLLBACK; }

session s2
step s2_insert	{ INSERT INTO iso_paths VALUES (100, jsonb_build_object('a', 100, 'b', 's2')); }
step s2_vac		{ VACUUM iso_paths; }
step s2_check	{ SELECT count(*) AS n, sum((doc->>'a')::int) AS sum_a, (SELECT count(*) FROM sift.check('iso_paths'::regclass, true)) AS problems FROM iso_paths; }

permutation s1_set s2_insert s1_commit s2_vac s2_check
permutation s1_set s2_insert s1_abort s2_vac s2_check
permutation s1_reset s2_insert s1_commit s2_vac s2_check
permutation s1_reset s2_insert s1_abort s2_vac s2_check
