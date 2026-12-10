# CREATE INDEX reserves the parent table before retaining the parent index lock, so the holder can lock the parent index and commit while the build waits for the table.
# ALTER INDEX SET connect reserves the parent table conditionally and reports 55P03 while the holder has ShareUpdateExclusiveLock. The retry after commit makes the journal.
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
permutation plain hlock alter hidx hend state alter state
