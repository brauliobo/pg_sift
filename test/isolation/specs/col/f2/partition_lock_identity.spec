# requires: col gates
# 1 and 4097 had the same heavyweight lock slot on each index.

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test;
	CREATE TABLE lock_items (id int, value int);
	CREATE INDEX lock_items_id ON lock_items USING sift_col (id);
	CREATE INDEX lock_items_value ON lock_items USING sift_col (value);
}

teardown { DROP TABLE lock_items; }

session holder
step hold_id    { BEGIN; SELECT sift._test_f2_partition_lock('lock_items_id', 2, 1) AS h; }
step hold_value { BEGIN; SELECT sift._test_f2_partition_lock('lock_items_value', 1, 1) AS h; }
step legacy_locks { DO $$ BEGIN
		PERFORM sift._test_f2_partition_lock_tag(20983, 1397948416), sift._test_f2_partition_lock_tag(20984, 1);
		PERFORM pg_advisory_xact_lock(20983, 1397948416), pg_advisory_xact_lock(20984, 1);
	END $$; }
step release    { COMMIT; }

session reader
step reader_begin   { BEGIN; }
step reader_commit  { COMMIT; }
step visible        { SELECT kind, detail, mode, granted AS g FROM sift.locks WHERE relation = 'lock_items_id'::regclass AND waiting_since IS NULL ORDER BY detail; }
step legacy_visible { SELECT kind, count(*) AS n FROM sift.locks WHERE kind IN ('orphan sweep', 'rewrite slot') GROUP BY kind ORDER BY kind; }
step other_id       { SELECT sift._test_f2_partition_lock('lock_items_id', 1, 0) AS a; }
step other_value    { SELECT sift._test_f2_partition_lock('lock_items_value', 1, 0) AS a; }
step distinct_id    { SELECT sift._test_f2_partition_lock('lock_items_id', 4097, 0) AS a; }
step distinct_value { SELECT sift._test_f2_partition_lock('lock_items_value', 4097, 0) AS a; }
step same_id        { SELECT sift._test_f2_partition_lock('lock_items_id', 2, 0) AS a; }
step same_value     { SELECT sift._test_f2_partition_lock('lock_items_value', 1, 0) AS a; }

permutation hold_id legacy_locks visible legacy_visible other_value distinct_id release
permutation hold_id reader_begin same_id release reader_commit
permutation hold_value other_id distinct_value release
permutation hold_value reader_begin same_value release reader_commit
