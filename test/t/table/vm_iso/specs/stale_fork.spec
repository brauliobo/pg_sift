# A delete clears the bit of its vblock in the visibility map, so that the scans after it read the row and meet its deleter. A backend that read the map before VACUUM made its fork keeps
# the size it saw (no page) until it takes a lock it did not hold: a DELETE whose subquery read the shift before VACUUM, and that holds every lock it needs, must still find the bit VACUUM
# set since and clear it. Left set, the scans after the commit count the deleted row, and a SERIALIZABLE transaction that reads the shift never learns that it depends on the deleter (a
# write skew: the shift left empty). s1off waits on an advisory lock between its subquery and its delete. Run by test/t/table/vm.sh on a server that preloads pg_sift.

setup
{
	CREATE TABLE vm_f (shift int, doc int, PRIMARY KEY (shift, doc)) USING sift_table;
	INSERT INTO vm_f SELECT s, d FROM generate_series(0, 999) s, generate_series(1, 2) d;
	ANALYZE vm_f;
}

teardown
{
	DROP TABLE vm_f;
}

session s0
step s0l	{ SELECT pg_advisory_lock(1); }
step s0u	{ SELECT pg_advisory_unlock(1); }

session s1
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step s1b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1off	{ DELETE FROM vm_f WHERE shift = 7 AND doc = 1 AND (SELECT count(*) FROM vm_f WHERE shift = 7) + (SELECT 0 FROM pg_advisory_xact_lock(1)) >= 2; }
step s1c	{ COMMIT; }

session s2
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step s2b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1; }
step s2off	{ DELETE FROM vm_f WHERE shift = 7 AND doc = 2 AND (SELECT count(*) FROM vm_f WHERE shift = 7) >= 2; }
step s2c	{ COMMIT; }

session s3
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step s3v	{ VACUUM vm_f; }
step s3ios	{ SELECT count(*) AS on_shift FROM vm_f WHERE shift = 7; }
step s3tbl	{ SELECT count(*) AS on_shift FROM vm_f WHERE shift + 0 = 7; }

permutation s0l s1b s1off s3v s0u s1c s3ios s3tbl
permutation s0l s1b s2b s1off s3v s0u s1c s2off s2c s3ios s3tbl
