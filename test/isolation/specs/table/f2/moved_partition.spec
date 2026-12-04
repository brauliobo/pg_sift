# An UPDATE that moves a row of a sift_table partition to another partition leaves a delete that names no successor but the moved-partitions address: a writer that waited for it and
# finds the delete committed fails with a serialization error, as on a heap, instead of changing nothing.
# requires: build col

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_mp (id int, tenant_id int, label text) PARTITION BY LIST (tenant_id);
	CREATE TABLE iso_mp_1 PARTITION OF iso_mp FOR VALUES IN (1) USING sift_table WITH (autovacuum_enabled = off);
	CREATE TABLE iso_mp_2 PARTITION OF iso_mp FOR VALUES IN (2) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO iso_mp VALUES (1, 1, 'old'), (2, 1, 'old');
}

teardown
{
	DROP TABLE iso_mp;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; }
step s1_begin { BEGIN; }
step s1_move { UPDATE iso_mp SET tenant_id = 2 WHERE id = 1; }
step s1_flush { SELECT count(*) FROM iso_mp; }
step s1_commit { COMMIT; }

session s2
setup { SET max_parallel_workers_per_gather = 0; }
step s2_update { UPDATE iso_mp SET label = 'new' WHERE id = 1; }
step s2_delete { DELETE FROM iso_mp WHERE id = 1; }
step s2_lock { SELECT id FROM iso_mp WHERE id = 1 FOR UPDATE; }

session s3
step s3_read { SELECT tableoid::regclass AS part, id, tenant_id, label FROM iso_mp ORDER BY id; }

permutation s1_begin s1_move s2_update s1_commit s3_read
permutation s1_begin s1_move s1_flush s2_delete s1_commit s3_read
permutation s1_begin s1_move s2_lock s1_commit s3_read
