# SERIALIZABLE and the members of a scope key that a sift.in_scope() read probes in the pairs: a read outside SERIALIZABLE keeps the members in the
# probe cache of the backend under its snapshot, and a SERIALIZABLE read with the same snapshot must still probe the pairs, whose scan takes the
# predicate locks. Two transactions that each read the facts of the members of key 2 and then insert, the one a pair of key 2 and the other a fact of
# a member of key 2, are a write skew, and the second one to commit fails with 40001.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_pc_pr (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
	INSERT INTO iso_pc_pr SELECT m, 1 + m % 5 FROM generate_series(1, 40) m;
	CREATE TABLE iso_pc (id int PRIMARY KEY, member_id int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
	INSERT INTO iso_pc SELECT g, 1 + g % 40, g % 97 FROM generate_series(1, 6000) g;
	CREATE INDEX iso_pc_col ON iso_pc USING sift_col (id, member_id, amount) WITH (scope = 'key_id: member_id -> iso_pc_pr(member_id, key_id)');
}

setup
{
	VACUUM (ANALYZE) iso_pc, iso_pc_pr;
}

teardown
{
	DROP TABLE iso_pc, iso_pc_pr;
}

session s1
setup		{ SET max_parallel_workers_per_gather = 0; }
step s1prime	{ SELECT count(*), sum(amount) FROM iso_pc f WHERE sift.in_scope('iso_pc_col'::regclass, 'key_id', f.member_id, 2); }
step s1b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1r	{ SELECT count(*), sum(amount) FROM iso_pc f WHERE sift.in_scope('iso_pc_col'::regclass, 'key_id', f.member_id, 2); }
step s1i	{ INSERT INTO iso_pc VALUES (6001, 2, 10); }
step s1c	{ COMMIT; }

session s2
setup		{ SET max_parallel_workers_per_gather = 0; }
step s2b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r	{ SELECT count(*), sum(amount) FROM iso_pc f WHERE sift.in_scope('iso_pc_col'::regclass, 'key_id', f.member_id, 2); }
step s2i	{ INSERT INTO iso_pc_pr VALUES (41, 2); }
step s2c	{ COMMIT; }

permutation s1prime s1b s2b s1r s2r s1i s2i s1c s2c
