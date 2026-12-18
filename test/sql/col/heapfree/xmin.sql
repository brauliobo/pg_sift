-- A heap sift_col index with track_changes answers without the heap for the rows whose inserters it knows committed before the snapshot: the segments say so (the xid
-- stamp), the records of the write buffer carry the xid of their transaction, and the tombstone log tells what was deleted. Every case runs the same aggregate three ways: the
-- heap-free read, the same index with sift.test_no_heapfree (the heap checks every page) and no sift plan at all (the oracle), and says whether the heap pages a read touched
-- went away. A read must give the oracle's rows in every case, whether it reads the heap or not; a mutant that ignores the tombstones or the stamps must not.
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION pg_sift_test;
-- Format 1: the tombstone log and the segment stamps are Format 1 (col/f1/tomblog.c, xstamp.h).
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE events (id int PRIMARY KEY, tenant_id int NOT NULL, counter_a int, label text) WITH (autovacuum_enabled = false, fillfactor = 100);
INSERT INTO events SELECT i, i % 10, i, 'x' FROM generate_series(1, 20000) i;
CREATE INDEX events_c ON events USING sift_col (id, tenant_id, counter_a) WITH (track_changes = 'id');
VACUUM events;
\set track_mode 'id'
\set index_cols 'id, tenant_id, counter_a'
\set check_rolled_back_upsert true
\ir test/common/sql/col/track/states.sql
