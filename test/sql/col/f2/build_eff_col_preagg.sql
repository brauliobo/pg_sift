\set ECHO none
\set ON_ERROR_STOP on
\set QUIET on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_walinspect;
\pset format unaligned
\pset tuples_only on
\ir test/common/sql/col/f2/derived.sql
SET sift.format_version = '2.1';
SET sift.test_limits = 'f2_granule_rows=256,wide_part_min_cols=8';
SET max_parallel_maintenance_workers = 1;
SET maintenance_work_mem = '48MB';

CREATE FUNCTION pg_temp.build_sample_bytes() RETURNS bigint
AS 'pg_sift', 'sift_test_build_sample_bytes' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.build_init_lsn() RETURNS pg_lsn
AS 'pg_sift', 'sift_test_build_init_lsn' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.point_keys(regclass) RETURNS text
AS 'pg_sift', 'sift_test_f2_point_keys' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.toast_blocks(tbl regclass) RETURNS bigint LANGUAGE sql AS $$
	SELECT toast_blks_hit + toast_blks_read FROM pg_statio_user_tables WHERE relid = tbl
$$;

CREATE FUNCTION pg_temp.temp_bytes() RETURNS bigint LANGUAGE sql AS $$
	SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()
$$;

CREATE FUNCTION pg_temp.wal_blocks(idx regclass, lo pg_lsn, hi pg_lsn)
RETURNS TABLE(lsn pg_lsn, blk bigint, bytes int) LANGUAGE sql AS $$
	SELECT w.start_lsn, w.relblocknumber, w.record_length
	FROM pg_get_wal_block_info(lo, hi, false) w
	WHERE w.relfilenode = pg_relation_filenode(idx)
	  AND w.reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
	  AND w.relforknumber = 0
$$;

CREATE FUNCTION pg_temp.wal_bytes(idx regclass, lo pg_lsn, hi pg_lsn) RETURNS bigint LANGUAGE sql AS $$
	SELECT sum(bytes) FROM (
		SELECT DISTINCT lsn, bytes FROM pg_temp.wal_blocks(idx, lo, hi)
	) records
$$;

-- A domain keeps the JSONB document as one datum, without declared paths.
CREATE DOMAIN document AS jsonb;
CREATE TABLE docs (
	id bigint, body text, payload bytea, amount numeric, doc document,
	x1 float8, x2 float8, x3 float8, x4 float8, x5 float8
) WITH (parallel_workers = 1, autovacuum_enabled = off);
ALTER TABLE docs ALTER body SET STORAGE EXTERNAL, ALTER payload SET STORAGE EXTERNAL, ALTER doc SET STORAGE EXTERNAL;
INSERT INTO docs
SELECT i, repeat(md5(i::text), 96), decode(repeat(md5((-i)::text), 160), 'hex'),
	('1.' || repeat((i % 9 + 1)::text, 500))::numeric,
	jsonb_build_object('body', CASE WHEN i % 256 = 0 THEN repeat(md5(i::text), 6400) ELSE md5(i::text) END),
	sin(i), cos(i), sin(i/3.0), cos(i/5.0), sin(i/7.0)
FROM generate_series(1, 8192) i ORDER BY i * 7919 % 8192;
VACUUM (FREEZE, ANALYZE) docs;
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.toast_blocks('docs') AS toast_before \gset
SELECT sum(length(md5(body)) + length(md5(payload)) + length(doc::text) + scale(amount)) FROM docs \g /dev/null
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.toast_blocks('docs') - :toast_before AS toast_once \gset

SELECT $$CREATE INDEX %I ON docs USING sift_col (id, body, payload, amount, doc, x1, x2, x3, x4, x5)
	WITH (key_order = 'id', preagg = %L, track_changes = 'off')$$ AS build \gset
SELECT pg_current_wal_insert_lsn() AS lo, pg_temp.temp_bytes() AS temp_before, pg_temp.toast_blocks('docs') AS toast_before \gset
SELECT format(:'build', 'docs_basic', 'basic') \gexec
SELECT pg_current_wal_insert_lsn() AS hi \gset
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT workers_launched AS basic_workers, ambuild_temp_bytes AS basic_stage_temp,
	pg_temp.temp_bytes() - :temp_before AS basic_temp,
	pg_temp.wal_bytes('docs_basic', :'lo', :'hi')::numeric / pg_relation_size('docs_basic') AS basic_wal,
	pg_temp.toast_blocks('docs') - :toast_before AS basic_toast, pg_temp.build_sample_bytes() AS basic_sample
FROM sift._test_build_stats() \gset
SELECT 'basic omits SEC_PREAGG', coalesce(sum(preagg_bytes), -1) = 0
FROM sift.parts('docs_basic') WHERE kind = 'immutable';
SELECT 'basic wide parts', count(*) > 0 AND bool_and((fmt21_flags & 1) <> 0)
FROM sift._test_f2_part_versions('docs_basic');

SET enable_seqscan = off;
SELECT 'exact count', count(*) = 8192 FROM docs;
SET sift.enable_agg = off;
SET enable_bitmapscan = off;
SELECT 'count heap fetches zero', EXISTS (
	SELECT FROM pg_temp.derived_nodes(pg_temp.derived_plan('SELECT count(*) FROM docs')) n
	WHERE n->>'Node Type' = 'Index Only Scan' AND n->>'Index Name' = 'docs_basic' AND (n->>'Heap Fetches')::int = 0
);
RESET enable_bitmapscan;
RESET sift.enable_agg;
RESET enable_seqscan;
DROP INDEX docs_basic;

SELECT pg_current_wal_insert_lsn() AS lo, pg_temp.temp_bytes() AS temp_before, pg_temp.toast_blocks('docs') AS toast_before \gset
SELECT format(:'build', 'docs_off', 'off') \gexec
SELECT pg_current_wal_insert_lsn() AS hi \gset
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT workers_launched AS off_workers, ambuild_temp_bytes AS off_stage_temp,
	pg_temp.temp_bytes() - :temp_before AS off_temp,
	pg_temp.wal_bytes('docs_off', :'lo', :'hi')::numeric / pg_relation_size('docs_off') AS off_wal,
	pg_temp.toast_blocks('docs') - :toast_before AS off_toast, pg_temp.build_sample_bytes() AS off_sample
FROM sift._test_build_stats() \gset
SELECT 'off wide parts', count(*) > 0 AND bool_and((fmt21_flags & 1) <> 0)
FROM sift._test_f2_part_versions('docs_off');
SELECT 'workers', :basic_workers >= 1 AND :off_workers >= 1;
SELECT 'no temp', :basic_temp = 0 AND :off_temp = 0 AND :basic_stage_temp = 0 AND :off_stage_temp = 0;
SELECT 'wal bounded', greatest(:basic_wal, :off_wal) <= 1.35;
SELECT 'toast bounded', :toast_once > 0 AND greatest(:basic_toast, :off_toast) <= :toast_once * 1.15;
SELECT 'sample bounded', least(:basic_sample, :off_sample) > 0 AND greatest(:basic_sample, :off_sample) <= 32 * 1024 * 1024;

-- The dense column spends the point-directory budget first. The sparse column grows after the dense one is dropped.
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1740kB';
CREATE TABLE events (id int, item int, grp int, x1 float8, x2 float8, x3 float8, active bool, filler text);
INSERT INTO events
SELECT i, i, CASE WHEN i % 2 = 0 THEN (i / 2) % 12000 END, sin(i), cos(i), sin(i/3.0), i % 2 = 0, repeat('x', 1024)
FROM generate_series(1, 48000) i ORDER BY i * 7919 % 48000;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_point ON events USING sift_col (id, item, grp, x1, x2, x3, active, filler)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'off');
SELECT 'point directory kept', partitions = 2 AND stage_chunks_encoded > 0 AND (
	SELECT count(*) = 2 AND bool_and(keys ~ '^1:grp:[01]:[0-9]+$')
	FROM unnest(string_to_array(pg_temp.point_keys('events_point'), ' | ')) keys
) FROM sift._test_build_stats();
DROP INDEX events_point;

-- Count only the index's Block 0 records through the initial root publication.
ALTER TABLE events SET (parallel_workers = 2);
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '1MB';
SELECT pg_current_wal_insert_lsn() AS lo \gset
CREATE INDEX events_ranges ON events USING sift_col (id, item, grp, x1, x2, x3, active)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'off');
SELECT 'split WAL bounded', partitions >= 4 AND (
	SELECT count(DISTINCT lsn) BETWEEN 3 AND 4
	FROM pg_temp.wal_blocks('events_ranges', :'lo', pg_temp.build_init_lsn()) WHERE blk = 0
) FROM sift._test_build_stats();
SELECT 'split rows exact', sum(total_rows) = 48000 FROM sift._test_f2_partitions('events_ranges');
DROP TABLE events, docs;
DROP DOMAIN document;
DROP EXTENSION pg_walinspect, pg_sift_test, pg_sift;
