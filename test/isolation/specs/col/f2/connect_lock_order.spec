# A connect that makes the journal of its parent index reserves the parent table (ShareUpdateExclusiveLock, no writer held out) before it locks the parent index: a session that holds the parent table in the mode of a
# VACUUM and then locks the parent index (COMMENT ON INDEX takes it in ShareUpdateExclusiveLock) waits for nothing of the connect, which waits for the table, and neither is chosen by the
# deadlock detector. A connect that holds the parent index already (it resolved the connection under it) only tries the table briefly: a session that holds the parent table and
# then takes the parent index exclusively (ALTER INDEX SET TABLESPACE, as DROP or REINDEX INDEX CONCURRENTLY do) is never waited for, by CREATE INDEX or by ALTER INDEX SET connect.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE iso_cl_parent (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = off);
	INSERT INTO iso_cl_parent SELECT i, 'l' || i FROM generate_series(1, 200) i;
	CREATE INDEX iso_cl_parent_col ON iso_cl_parent USING sift_col (id, label) WITH (track_changes = 'id');
	CREATE TABLE iso_cl_child (id int PRIMARY KEY, parent_id int, v int) WITH (autovacuum_enabled = off);
	INSERT INTO iso_cl_child SELECT i, 1 + i % 200, i % 10 FROM generate_series(1, 2000) i;
}

teardown
{
	DROP TABLE iso_cl_child, iso_cl_parent;
}

session holder
step hlock	{ BEGIN; LOCK TABLE iso_cl_parent IN SHARE UPDATE EXCLUSIVE MODE; }
step hcomment	{ COMMENT ON INDEX iso_cl_parent_col IS 'held'; }
step hidx	{ ALTER INDEX iso_cl_parent_col SET TABLESPACE pg_default; }
step hend	{ COMMIT; }

session connector
step connect	{ CREATE INDEX iso_cl_child_col ON iso_cl_child USING sift_col (id, parent_id, v) WITH (connect = 'parent_id -> iso_cl_parent(id)'); }
step plain	{ CREATE INDEX iso_cl_child_col ON iso_cl_child USING sift_col (id, parent_id, v); }
step alter	{ ALTER INDEX iso_cl_child_col SET (connect = 'parent_id -> iso_cl_parent(id)'); }
step state	{ SELECT child::text AS child, parent::text AS parent, lineage IS NOT NULL AS journaled FROM sift.col_connections ORDER BY 1; }

permutation hlock connect hcomment hend state
permutation hlock connect hidx hend state
permutation plain hlock alter hidx hend state
