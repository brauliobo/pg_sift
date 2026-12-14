-- Fast regression tests for Format 2.0 preagg v2, skip join, and projection cube budget/offset ceilings.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = on;
\set VERBOSITY terse

CREATE FUNCTION same_agg(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO b;
	RESET sift.enable_agg;
	RETURN CASE WHEN a = b THEN 'same' ELSE 'DIFF' END;
END $$;

CREATE FUNCTION same_heap(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_idx text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO via_idx;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO via_heap;
	RETURN CASE WHEN via_idx = via_heap THEN 'same' ELSE 'DIFF' END;
END $$;

CREATE FUNCTION uses_derived(q text, idx text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; found boolean := false;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		found := found OR line LIKE '%Derived Index: ' || idx || '%';
	END LOOP;
	RETURN found;
END $$;

CREATE FUNCTION preagg_granules(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
	END LOOP;
	RETURN n;
END $$;

-- 1. #25-preagg: declared/exempt preagg cubes degrade cleanly via SIFT_GDESC_PREAGG_SKIP on build and join when gran_dir_off/dist reaches cap
SET sift.test_limits = 'f2_granule_rows=512, preagg_off_max=8192';
CREATE TABLE events (id int, k1 int, k2 int, v int8, pad text) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i % 25, i % 30, i % 1000, repeat('x', 80) FROM generate_series(1, 4096) i;
CREATE INDEX events_idx ON events USING sift_col (id, k1, k2, v, pad) WITH (key_order = 'id', preagg = 'cube(k1: v; k2)');
VACUUM (FREEZE, ANALYZE) events;
SELECT sift.col_verify('events_idx') AS preagg_build_ok;
SELECT preagg_granules('SELECT k1, count(*), sum(v) FROM events GROUP BY k1') BETWEEN 1 AND 7 AS build_partial_preagg;
SELECT same_agg('SELECT k1, count(*), sum(v) FROM events GROUP BY k1') AS build_k1,
       same_agg('SELECT k2, count(*), sum(v) FROM events GROUP BY k2') AS build_k2,
       same_agg('SELECT k1, k2, count(*), sum(v) FROM events GROUP BY k1, k2') AS build_k12,
       same_agg('SELECT count(*), sum(v) FROM events') AS build_global;

INSERT INTO events SELECT i, i % 25, i % 30, i % 1000, repeat('y', 80) FROM generate_series(4097, 8192) i;
VACUUM (FREEZE, ANALYZE) events;
SELECT sift.merge('events_idx', true) >= 0 AS preagg_merged;
SELECT sift.col_verify('events_idx') AS preagg_join_ok;
SELECT same_agg('SELECT k1, count(*), sum(v) FROM events GROUP BY k1') AS join_k1,
       same_agg('SELECT k2, count(*), sum(v) FROM events GROUP BY k2') AS join_k2,
       same_agg('SELECT k1, k2, count(*), sum(v) FROM events GROUP BY k1, k2') AS join_k12,
       same_agg('SELECT count(*), sum(v) FROM events') AS join_global;

-- Also verify dist.len overflow marks SIFT_GDESC_PREAGG_SKIP cleanly
SET sift.test_limits = 'f2_granule_rows=512, preagg_off_max=4096';
CREATE TABLE events_dist (id int, g int, c text, v int8, pad text) WITH (autovacuum_enabled = false);
INSERT INTO events_dist SELECT i, i % 4, 'c' || (i % 768), i % 100, repeat('z', 200) FROM generate_series(1, 8192) i;
CREATE INDEX events_dist_idx ON events_dist USING sift_col (id, g, c, v, pad) WITH (key_order = 'id', preagg = 'cube(g: v; distinct(c))');
VACUUM (FREEZE, ANALYZE) events_dist;
SELECT sift.col_verify('events_dist_idx') AS preagg_dist_ok;
SELECT skipped > 0 AND cells > 0 AND mismatched = 0 AS dist_skipped
FROM sift._test_preagg_v2_check('events_dist_idx');
SELECT same_agg(q) AS dist_parity, preagg_granules(q) BETWEEN 1 AND 15 AS dist_partial
FROM (VALUES ('SELECT g, count(DISTINCT c), sum(v) FROM events_dist GROUP BY g')) v(q);
SET sift.test_limits = 'f2_granule_rows=512';
REINDEX INDEX events_dist_idx;
SELECT skipped = 0 AND mismatched = 0 AS dist_fits
FROM sift._test_preagg_v2_check('events_dist_idx');

-- 2. #25-skip: sift_skip_join drops excess streams cleanly under skip_off_max without crash or SIFT_INVARIANT
RESET sift.test_limits;
CREATE TABLE docs (id int, a int, b int, c text, d text) WITH (autovacuum_enabled = false);
CREATE INDEX docs_idx ON docs USING sift_col (id, a, b, c, d) WITH (key_order = 'id');
INSERT INTO docs SELECT i, i % 500, i % 700, 'tag_' || md5(i::text), 'val_' || md5((i * 3)::text) FROM generate_series(1, 16384) i;
VACUUM (FREEZE) docs;
INSERT INTO docs SELECT i, i % 500, i % 700, 'tag_' || md5(i::text), 'val_' || md5((i * 3)::text) FROM generate_series(16385, 32768) i;
VACUUM (FREEZE) docs;
SET sift.test_limits = 'skip_off_max=512';
SELECT sift.merge('docs_idx', true) > 0 AS skip_merged_512;
SELECT count(*) = 1 AS joined_to_one_part FROM sift.parts('docs_idx');
SELECT sift.col_verify('docs_idx') AS skip_join_512_ok;
SELECT same_heap('SELECT id FROM docs WHERE a = 123') AS skip_a,
       same_heap('SELECT id FROM docs WHERE b = 456') AS skip_b,
       same_heap('SELECT id FROM docs WHERE c LIKE ''%abc%''') AS skip_like,
       same_heap('SELECT id FROM docs WHERE d = ''val_' || md5('999') || '''') AS skip_d;

INSERT INTO docs SELECT i, i % 500, i % 700, 'tag_' || md5(i::text), 'val_' || md5((i * 3)::text) FROM generate_series(32769, 49152) i;
VACUUM (FREEZE) docs;
SET sift.test_limits = 'skip_off_max=64';
SELECT sift.merge('docs_idx', true) > 0 AS skip_merged_64;
SELECT count(*) = 1 AS joined_again FROM sift.parts('docs_idx');
SELECT sift.col_verify('docs_idx') AS skip_join_64_ok;
SELECT same_heap('SELECT id FROM docs WHERE a = 123') AS skip0_a,
       same_heap('SELECT id FROM docs WHERE c LIKE ''%def%''') AS skip0_like;

-- 3. #36-proj: sift_preagg derived index with deletes and tight maintenance_work_mem keeps exact query parity
RESET sift.test_limits;
CREATE TABLE facts (id int, k int, v int8) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i / 10, (i * 7) % 1000 FROM generate_series(1, 10000) i;
CREATE INDEX facts_idx ON facts USING sift_col (id, k, v) WITH (key_order = 'id', preagg = 'off');
VACUUM (FREEZE) facts;
CREATE INDEX by_k ON facts USING sift_preagg (k) INCLUDE (v) WITH (measures = 'count(*), sum(v), min(v), max(v)', granularity = 'granule', base = 'facts_idx');
SELECT relation::text AS name, state, live_rows > 0 AS has_rows FROM sift.status('by_k');
SELECT count(*) = 0 AS proj_split_ok FROM sift.check('by_k', false, 100);
SELECT uses_derived('SELECT k, count(*), sum(v), min(v), max(v) FROM facts GROUP BY k', 'by_k') AS used_split;
SELECT same_heap('SELECT k, count(*), sum(v), min(v), max(v) FROM facts GROUP BY k') AS parity_split,
       same_heap('SELECT count(*), sum(v), min(v), max(v) FROM facts') AS parity_global;

DELETE FROM facts WHERE id % 50 = 0;
VACUUM facts;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('by_k');
SELECT count(*) = 0 AS proj_delete_ok FROM sift.check('by_k', false, 100);
SELECT same_heap('SELECT k, count(*), sum(v), min(v), max(v) FROM facts GROUP BY k') AS parity_after_delete;

SET maintenance_work_mem = '1MB';
CREATE TABLE items (id int, k int, v int8) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, i / 8, (i * 11) % 500 FROM generate_series(1, 48000) i;
CREATE INDEX items_idx ON items USING sift_col (id, k, v) WITH (key_order = 'id', preagg = 'off');
VACUUM (FREEZE) items;
CREATE INDEX by_item ON items USING sift_preagg (k) INCLUDE (v) WITH (measures = 'count(*), sum(v)', granularity = 'granule', base = 'items_idx');
SELECT relation::text AS name, state, live_rows > 0 AS mwm_has_rows FROM sift.status('by_item');
SELECT uses_derived('SELECT k, count(*), sum(v) FROM items GROUP BY k', 'by_item') AS used_mwm,
       same_heap('SELECT k, count(*), sum(v) FROM items GROUP BY k') AS parity_mwm;
RESET maintenance_work_mem;

DROP TABLE events, events_dist, docs, facts, items;
DROP FUNCTION preagg_granules(text), same_agg(text), same_heap(text), uses_derived(text, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
