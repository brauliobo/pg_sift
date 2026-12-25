\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.requests(regclass, int, bool DEFAULT false) RETURNS int
AS '$libdir/pg_sift', 'sift_test_f2_policy' LANGUAGE C STRICT;
CREATE TABLE facts (entity_id bigint, metrics int);
CREATE INDEX facts_col ON facts USING sift_col(entity_id, metrics) WITH (key_order = 'entity_id');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 5, 256);
SET sift.test_limits = 'compact_l0_max=12,f2_granule_rows=64';
SET max_parallel_maintenance_workers = 0;
INSERT INTO facts SELECT i, i FROM generate_series(0,1535) i WHERE i % 256 < 128;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') WHERE sift._test_f2_slab_flush('facts_col', part_id, key_lo);
INSERT INTO facts SELECT i, i FROM generate_series(0,1535) i WHERE i % 256 >= 128;
SELECT count(*) FROM sift._test_f2_partitions('facts_col') WHERE sift._test_f2_slab_flush('facts_col', part_id, key_lo);
BEGIN;
SET LOCAL sift.async_maintenance = on;
SELECT sift._test_f2_delete('facts_col', part_id, key_lo, 1, 1, 1, 1) FROM sift._test_f2_partitions('facts_col') WHERE part_id <= 2;
SELECT sift._test_f2_stage_flush('facts_col');
SELECT count(*) FILTER (WHERE sift._test_f2_pending('facts_col', part_id, key_lo) <> 'recs=0 pages=0') AS pending_before FROM sift._test_f2_partitions('facts_col');
SELECT pg_temp.requests('facts_col', 2) AS short_requests;
SELECT pg_temp.requests('facts_col', 2, true) AS rescan_requests;
SELECT (sift._test_f2_claim_route('facts_col', 2, 1, NULL))[1];
SELECT count(*) FILTER (WHERE sift._test_f2_pending('facts_col', part_id, key_lo) <> 'recs=0 pages=0') AS still_batched FROM sift._test_f2_partitions('facts_col');
SELECT count(sift._test_f2_delete('facts_col', part_id, key_lo, i, 1, 63, 1)) AS batches
FROM sift._test_f2_partitions('facts_col'), generate_series(2, 26) i WHERE part_id <= 2;
SELECT pg_temp.requests('facts_col', 2) AS partition_requests;
ROLLBACK;
SELECT split_part(sift.col_maintenance_due('facts_col'), ' ', 1)::int AS pressure;
SELECT (sift._test_f2_claim_route('facts_col', 3, 6, 1280))[1] = 0 AS relieved;
SELECT count(*) FILTER (WHERE l0_parts = 2) AS pairs_left FROM sift._test_f2_partitions('facts_col');
BEGIN;
INSERT INTO facts VALUES (1536, 1536);
SELECT sift._test_f2_stage_flush('facts_col');
SELECT sift._test_f2_claim_route('facts_col', 1, 6, 1280);
SELECT has_slab AS young_slab FROM sift._test_f2_partitions('facts_col') WHERE part_id = 6;
ROLLBACK;
SELECT start AS hole FROM sift._test_f2_alloc('facts_col', 128) \gset
SELECT start AS pinned FROM sift._test_f2_alloc('facts_col', 128) \gset
SELECT sift._test_f2_extend_file('facts_col', :pinned + 128) AS extended \gset
SELECT sift._test_f2_release('facts_col', :hole, 128, 'none');
SELECT sift._test_f2_reclaim('facts_col') AS reclaimed \gset
SELECT pg_temp.requests('facts_col', 8) AS interior_due;
SELECT sift._test_f2_release('facts_col', :pinned, 128, 'none');
SELECT pg_temp.requests('facts_col', 8) AS suffix_due;
DROP TABLE facts;
CREATE TABLE facts (entity_id int, metrics int, body text, updated_at int, event_date date, m1 int, m2 int, m3 int, m4 int);
INSERT INTO facts SELECT i, i, (SELECT string_agg(md5((i*20+j)::text), '') FROM generate_series(1,20) j), i, current_date, i,i,i,i FROM generate_series(1,24000) i;
CREATE INDEX facts_col ON facts USING sift_col(entity_id,metrics,body,updated_at,event_date,m1,m2,m3,m4);
UPDATE facts SET body = repeat(md5((-entity_id)::text), 20) WHERE entity_id <= 900;
SELECT sum(bytes) >= 64 * 8192 AS high_chain FROM sift.index_size_breakdown('facts_col') WHERE category = 'col_delta';
SELECT array_agg(part_gen ORDER BY part_gen) AS before FROM sift._test_f2_parts('facts_col', 1, NULL) \gset
SELECT sift._test_f2_claim_route('facts_col', 3, 1, NULL);
SELECT array_agg(part_gen ORDER BY part_gen) = :'before'::bigint[] AS protected FROM sift._test_f2_parts('facts_col', 1, NULL);
DROP TABLE facts;
CREATE TABLE dim_entities (entity_id int PRIMARY KEY, metrics int);
INSERT INTO dim_entities VALUES (1, 10), (2, 20);
CREATE INDEX dim_entities_col ON dim_entities USING sift_col(entity_id, metrics);
CREATE TABLE facts (entity_id int, metrics int);
CREATE INDEX facts_col ON facts USING sift_col(entity_id, metrics) WITH (connect = 'entity_id -> dim_entities(entity_id)');
BEGIN;
SAVEPOINT discarded_change;
UPDATE dim_entities SET metrics = 0;
ROLLBACK TO discarded_change;
RELEASE SAVEPOINT discarded_change;
UPDATE dim_entities SET metrics = metrics + 1;
UPDATE dim_entities SET metrics = metrics + 1;
COMMIT;
SELECT records AS changes FROM sift.col_connection_state('dim_entities_col');
VACUUM dim_entities;
SET enable_seqscan = off;
SELECT NOT EXISTS (
 (SELECT * FROM dim_entities WHERE entity_id > 0 EXCEPT ALL VALUES (1,12),(2,22))
 UNION ALL
 (VALUES (1,12),(2,22) EXCEPT ALL SELECT * FROM dim_entities WHERE entity_id > 0)
) AS same_rows;
SELECT count(*) = 1 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.slab.grace' AND unit = 'count' AND resource_id = 'slab_grace.visits';
SELECT count(*) = 11 AND bool_and(resource_id = 'jrnl_shm_init.visits' OR (backend_visits > 0) =
       (resource_id NOT IN ('mvcc_lock.visits', 'f2_journal_unaffected.visits'))) AS visited
FROM sift._test_phases() WHERE phase_id = 'col.journal.update' AND unit = 'count' AND resource_id IN (
    'changed_attrs.visits', 'f2_journal_unaffected.visits', 'trim_slot.visits', 'write_into_slot.visits',
    'already_changed.visits', 'hold.visits', 'journal_subxact.visits', 'resolve_changes.visits', 'mvcc_lock.visits',
    'jrnl_shm_init.visits', 'jrnl_shm_invalidate.visits');
SELECT count(*) = 1 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.tail.rehome' AND unit = 'count' AND resource_id = 'tail_slab_run_start.visits';
DROP TABLE facts, dim_entities;
CREATE TABLE quiet (id int PRIMARY KEY);
INSERT INTO quiet SELECT generate_series(1, 128);
CREATE INDEX quiet_col ON quiet USING sift_col(id) WITH (track_changes = 'id');
DELETE FROM quiet WHERE id = 1;
BEGIN;
SET LOCAL sift.async_maintenance = on;
SELECT pg_temp.requests('quiet_col', 2, true) AS transactional_requests;
ROLLBACK;
VACUUM quiet;
SELECT dirty_rows = 0 AS drained,
       (SELECT array_agg(id ORDER BY id) FROM quiet WHERE id > 0) = ARRAY(SELECT generate_series(2, 128)) AS same_rows
FROM sift.status('quiet_col');
DROP TABLE quiet;
DROP EXTENSION pg_sift_test, pg_sift;
