# The listings of every relation skip a temporary sift_table of another session, whose pages only that session reads: sift.indexes, sift.tier_status, sift.status(), sift.quarantine and the
# options a table has not applied answer for the other relations instead of failing.
# requires: col

setup
{
	SET sift.test_create_format1 = off;
	CREATE TABLE r10_listed (id int, at timestamptz NOT NULL) USING sift_table;
	INSERT INTO r10_listed VALUES (1, '2030-01-01');
}

teardown
{
	DROP TABLE r10_listed;
}

session owner
setup		{ SET sift.test_create_format1 = off; }
step otemp
{
	CREATE TEMP TABLE r10_tmp (id int, at timestamptz NOT NULL) USING sift_table;
	INSERT INTO r10_tmp SELECT i, timestamptz '2030-01-01' + i * interval '1 hour' FROM generate_series(1, 100) i;
	CREATE INDEX r10_tmp_p ON r10_tmp USING sift_proj (id);
	SELECT sift.set_tier_policy('r10_tmp', 'file:///tmp', '30 days') AS policy;
	CREATE TEMP TABLE r10_tmpheap (id int);
	CREATE INDEX r10_tmpheap_col ON r10_tmpheap USING sift_col (id);
}
step oread		{ SELECT count(*) AS indexes FROM sift.indexes WHERE am = 'sift_proj'; SELECT count(*) AS tiered FROM sift.tier_status; }

session other
step projections	{ SELECT count(*) AS indexes FROM sift.indexes WHERE am = 'sift_proj'; }
step tiers			{ SELECT count(*) AS tiered FROM sift.tier_status; }
step status			{ SELECT count(*) > 0 AS listed FROM sift.status() WHERE relation = 'r10_listed'::regclass; }
step quarantine		{ SELECT count(*) AS quarantined FROM sift.quarantine; }
step unapplied		{ SELECT sift_internal.table_options_unapplied(c.oid) AS unapplied FROM pg_class c WHERE c.relname = 'r10_tmp'; }

permutation otemp projections tiers status quarantine unapplied oread
