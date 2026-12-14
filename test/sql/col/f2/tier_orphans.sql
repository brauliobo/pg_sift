-- The objects of a relation that was rewritten (TRUNCATE, VACUUM FULL) are not deleted by the next maintenance: a standby that still replays the rewrite and a recovery to a time before it
-- read them. They are kept for the standby-safe grace, and a policy cannot be cleared while they are, so that no object is abandoned in the store.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
SELECT current_setting('data_directory') || '/p98_tier_orphans' AS tierdir \gset
\set mk 'cat >/dev/null && rm -rf ' :tierdir ' && mkdir -p ' :tierdir
COPY (SELECT 1) TO PROGRAM :'mk';
CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table;
INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100, md5(i::text) FROM generate_series(1, 5000) i;
VACUUM (FREEZE) ev;
-- The shared cache directory is keyed by database and policy id. A previous installation in this database may have warmed policy 1.
SELECT 'ev'::regclass::oid AS cold_policy_id \gset
ALTER TABLE sift.tier_policies ALTER COLUMN policy_id RESTART WITH :cold_policy_id;
SELECT sift.set_tier_policy('ev', 'file://' || :'tierdir', '30 days') AS policy;
VACUUM ev;
SELECT count(*) AS tiered FROM sift.tier_status;
SELECT substr(location, 8) AS objpath FROM sift.tier_status \gset
SELECT (pg_stat_file(:'objpath', true)).size > 0 AS object_there;
\pset format unaligned
CREATE FUNCTION batch_hits(regclass, boolean) RETURNS bigint AS 'pg_sift', 'sift_test_tier_batch' LANGUAGE C STRICT;
SELECT batch_hits('ev', false) AS chunk_reads;
DROP FUNCTION batch_hits(regclass, boolean);
SELECT count(*) AS mismatches FROM ev WHERE pad <> md5(id::text) OR v <> id % 100;

\pset format aligned
TRUNCATE ev;
VACUUM ev;
SELECT count(*) AS tiered FROM sift.tier_status;
SELECT (pg_stat_file(:'objpath', true)).size > 0 AS object_kept_after_truncate;
VACUUM ev;
SELECT (pg_stat_file(:'objpath', true)).size > 0 AS object_kept_after_second_vacuum;

CREATE FUNCTION p98_try(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN 'allowed'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;
SELECT p98_try($$SELECT sift.clear_tier_policy('ev')$$) AS clear_while_objects_wait;
SELECT count(*) AS policies FROM sift.tier_policies;
SELECT (pg_stat_file(:'objpath', true)).size > 0 AS object_kept_after_refused_clear;

\pset format unaligned
SELECT phase_id, count(*) AS owners, bool_and(backend_visits > 0) AS visited
FROM sift._test_phases()
WHERE unit = 'count' AND phase_id IN ('col.tier.cache', 'col.tier.read', 'col.tier.sweep')
  AND resource_id IN ('recover_directory.visits', 'cache_publish.visits', 'remote_read_ranges.visits',
      'verify_batch.visits', 'cache_read_batch.visits', 'next_chunk.visits', 'scatter_chunk.visits',
      'sweep_store.visits', 'mark_exists.visits')
GROUP BY phase_id ORDER BY phase_id;
DROP FUNCTION p98_try(text);
DROP TABLE ev;
\set rm 'cat >/dev/null && rm -rf ' :tierdir
COPY (SELECT 1) TO PROGRAM :'rm';
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
