# An index built over rows whose column delta of an indexed column is newer than the snapshots still open is unusable to them (pg_index.indcheckxmin), as an index over a broken HOT chain of a
# heap: a REPEATABLE READ transaction that began before the update reads the old value through a scan of the table, not the new value through the index.
# requires: build col

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_ibd (id int PRIMARY KEY, counter_a int, counter_b int, label text) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO iso_ibd SELECT g, g * 10, g, 'l' FROM generate_series(1, 50) g;
	CREATE TABLE iso_ibd_other (id int);
}

teardown
{
	DROP TABLE iso_ibd;
	DROP TABLE iso_ibd_other;
}

session s1
setup { SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step s1_begin { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM iso_ibd_other; }
step s1_read { SELECT id, counter_a FROM iso_ibd WHERE counter_a = 10; }
step s1_commit { COMMIT; }

session s2
step s2_update { UPDATE iso_ibd SET counter_a = 99 WHERE id = 1; }
step s2_index { CREATE INDEX iso_ibd_counter_a ON iso_ibd (counter_a); }
step s2_checkxmin { SELECT indcheckxmin FROM pg_index WHERE indexrelid = 'iso_ibd_counter_a'::regclass; }

permutation s1_begin s2_update s2_index s2_checkxmin s1_read s1_commit
