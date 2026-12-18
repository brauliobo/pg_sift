-- A heap sift_col index with track_changes = 'ctid' (no key column: the table has no primary key and the index does not hold the unique column) answers without the heap for the rows
-- whose inserters it knows committed before the snapshot, as the index that tracks a key does (col_heapfree_xmin): the tombstone log is written by row triggers, with the address of each version a
-- statement ends. Every case runs the same aggregate three ways: the heap-free read, the same index with sift.test_no_heapfree (the heap checks every page) and no sift plan at all (the
-- oracle). A read must give the oracle's rows in every case; a mutant that ignores the tombstones must not.
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION pg_sift_test;
-- Format 1: the tombstone log and the row queue of track_changes are Format 1.
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE events (id int NOT NULL, tenant_id int NOT NULL, counter_a int, label text) WITH (autovacuum_enabled = false, fillfactor = 90);
CREATE UNIQUE INDEX events_id ON events (id);
INSERT INTO events SELECT i, i % 10, i, 'x' FROM generate_series(1, 20000) i;
CREATE INDEX events_c ON events USING sift_col (tenant_id, counter_a) WITH (track_changes = 'ctid');
VACUUM events;
\set track_mode 'ctid'
\set index_cols 'tenant_id, counter_a'
\set check_rolled_back_upsert false
\ir test/common/sql/col/track/states.sql
