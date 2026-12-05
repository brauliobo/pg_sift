# SERIALIZABLE and the members a sift.in_scope() read of a scope of two paths probes through the groups of a key: a read outside SERIALIZABLE keeps the members of each group in the
# probe cache of the backend, and a SERIALIZABLE read must still probe the btree of the via relation (index only on its all-visible pages, which it locks), whose scan takes the
# predicate locks. Two transactions that each read the facts of the members of key 2 and then insert, the one a member into a group of key 2 and the other a fact of that member, are a
# write skew, and the second one to commit fails with 40001.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_tp_links (id int PRIMARY KEY, k int NOT NULL, m int, g int) WITH (autovacuum_enabled = false);
	CREATE UNIQUE INDEX iso_tp_links_direct ON iso_tp_links (m, k);
	CREATE UNIQUE INDEX iso_tp_links_group ON iso_tp_links (g, k);
	CREATE INDEX iso_tp_links_key ON iso_tp_links (k) INCLUDE (m, g);
	CREATE TABLE iso_tp_members (g int NOT NULL, m int NOT NULL, PRIMARY KEY (g, m)) WITH (autovacuum_enabled = false);
	CREATE INDEX iso_tp_links_by_member ON iso_tp_links USING sift_col (m, k) WITH (track_changes = 'ctid');
	CREATE INDEX iso_tp_links_by_group ON iso_tp_links USING sift_col (g, k) WITH (track_changes = 'ctid');
	CREATE INDEX iso_tp_members_by_member ON iso_tp_members USING sift_col (m, g) WITH (track_changes = 'ctid');
	INSERT INTO iso_tp_members SELECT 1 + m % 5, m FROM generate_series(1, 40) m;
	INSERT INTO iso_tp_links SELECT g, 1 + g % 3, NULL, g FROM generate_series(1, 5) g;
	CREATE TABLE iso_tp (id int PRIMARY KEY, m int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
	INSERT INTO iso_tp SELECT i, 1 + i % 40, i % 97 FROM generate_series(1, 6000) i;
	CREATE INDEX iso_tp_col ON iso_tp USING sift_col (id, m, amount) WITH (scope = 'k: m -> iso_tp_links(m, k) | iso_tp_links(g, k) via iso_tp_members(g, m)');
}

setup
{
	VACUUM (ANALYZE) iso_tp, iso_tp_links, iso_tp_members;
}

teardown
{
	DROP TABLE iso_tp, iso_tp_links, iso_tp_members;
}

session s1
setup		{ SET max_parallel_workers_per_gather = 0; }
step s1prime	{ SELECT count(*), sum(amount) FROM iso_tp f WHERE sift.in_scope('iso_tp_col'::regclass, 'k', f.m, 2); }
step s1b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1r	{ SELECT count(*), sum(amount) FROM iso_tp f WHERE sift.in_scope('iso_tp_col'::regclass, 'k', f.m, 2); }
step s1i	{ INSERT INTO iso_tp VALUES (6001, 41, 10); }
step s1c	{ COMMIT; }

session s2
setup		{ SET max_parallel_workers_per_gather = 0; }
step s2b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2r	{ SELECT count(*), sum(amount) FROM iso_tp f WHERE sift.in_scope('iso_tp_col'::regclass, 'k', f.m, 2); }
step s2i	{ INSERT INTO iso_tp_members VALUES (2, 41); }
step s2c	{ COMMIT; }

permutation s1prime s1b s2b s1r s2r s1i s2i s1c s2c
