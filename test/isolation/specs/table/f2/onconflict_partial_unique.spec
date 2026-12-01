# Concurrent INSERT ... ON CONFLICT on a sift_table with a partial expression unique index:
# staged rows are visible to dirty-snapshot unique probes via SIFT_ROWLOCK_NEED_FLUSH without flushing every row eagerly.
# requires: build col

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE iso_oc_part (k int, label text, status int NOT NULL) USING sift_table WITH (autovacuum_enabled = off);
	CREATE UNIQUE INDEX iso_oc_part_uk ON iso_oc_part (lower(label)) WHERE status = 1;
}

teardown
{
	DROP TABLE iso_oc_part;
}

session s1
setup { SET max_parallel_workers_per_gather = 0; }
step s1_begin { BEGIN; }
step s1_insert { INSERT INTO iso_oc_part VALUES (1, 'Alpha', 1) ON CONFLICT DO NOTHING; }
step s1_commit { COMMIT; }
step s1_abort { ROLLBACK; }

session s2
setup { SET max_parallel_workers_per_gather = 0; }
step s2_begin { BEGIN; }
step s2_nothing { INSERT INTO iso_oc_part VALUES (2, 'ALPHA', 1) ON CONFLICT DO NOTHING; }
step s2_upsert { INSERT INTO iso_oc_part VALUES (2, 'ALPHA', 1) ON CONFLICT (lower(label)) WHERE status = 1 DO UPDATE SET k = EXCLUDED.k, label = EXCLUDED.label; }
step s2_inactive { INSERT INTO iso_oc_part VALUES (3, 'ALPHA', 0) ON CONFLICT DO NOTHING; }
step s2_commit { COMMIT; }

session s3
step s3_read { SELECT k, label, status FROM iso_oc_part ORDER BY k; }

# s2 waits for s1's staged row on lower(label), then skips on commit
permutation s1_begin s2_begin s1_insert s2_nothing(s1_commit) s1_commit s2_commit s3_read

# s1 aborts: s2 inserts its row
permutation s1_begin s2_begin s1_insert s2_nothing(s1_abort) s1_abort s2_commit s3_read

# s2 upserts after s1 commits
permutation s1_begin s2_begin s1_insert s2_upsert(s1_commit) s1_commit s2_commit s3_read

# inactive partial predicate (status = 0) does not conflict or block
permutation s1_begin s2_begin s1_insert s2_inactive s2_commit s1_commit s3_read
