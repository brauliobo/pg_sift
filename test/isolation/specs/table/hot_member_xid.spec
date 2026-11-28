# A transaction that took its xid before it updated a row (here by asking for it; in the load gate by a CREATE TEMP TABLE before an advisory lock) ends a
# member of a HOT chain with an xid older than the updates before it. While another transaction holds the horizon between them, VACUUM finds the update
# of that member removable and the ones before it not: the root keeps its entry, so the member has to keep its own, or the chain ends at a cleared
# row, an index fetch of the key finds nothing and the b-tree entry of the root is marked dead once the root is frozen (pool_secdef_searchpath_advisory).
# requires: tam

setup
{
	SET sift.test_create_format1 = on;
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE iso_hm (id int PRIMARY KEY, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
	INSERT INTO iso_hm VALUES (1, 0), (2, 0);
}

teardown
{
	DROP TABLE iso_hm;
}

session a
setup		{ SET sift.async_maintenance = off; }
step axid	{ BEGIN; SELECT pg_current_xact_id() IS NOT NULL AS has_xid; }
step aup	{ UPDATE iso_hm SET v = v + 10 WHERE id = 1; }
step aend	{ COMMIT; }

session h
setup		{ SET sift.async_maintenance = off; }
step hxid	{ BEGIN; SELECT pg_current_xact_id() IS NOT NULL AS has_xid; }
step hend	{ COMMIT; }

session u
setup		{ SET sift.async_maintenance = off; }
step uup	{ UPDATE iso_hm SET v = v + 1 WHERE id = 1; }

session v
setup		{ SET sift.async_maintenance = off; }
step vac	{ VACUUM iso_hm; }

session r
setup		{ SET sift.async_maintenance = off; SET enable_seqscan = off; SET enable_bitmapscan = off; }
step rget	{ SELECT id, v FROM iso_hm WHERE id = 1; }

permutation axid hxid uup uup aup aend vac rget hend vac rget
