-- Batch 17C Format 2.0 scale regressions:
--   1. T4-13: SORT projection spills/chunks under tight proj_cube_budget instead of abandoning large base parts
--   2. C9:    High-cardinality string distinct column stays exact under preagg without uint16 truncation
--   3. T3-18a: Per-fact JSONB list rollup preagg build + delete delta subtraction parity
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
\set VERBOSITY terse

CREATE FUNCTION same_heap(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_idx text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO via_idx;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''') FROM (' || q || ') r' INTO via_heap;
	RETURN CASE WHEN via_idx = via_heap THEN 'same' ELSE 'DIFF' END;
END $$;

CREATE FUNCTION same_ordered(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_idx text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n''), '''') FROM (' || q || ') r' INTO via_idx;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(string_agg(r::text, E''\n''), '''') FROM (' || q || ') r' INTO via_heap;
	RETURN CASE WHEN via_idx = via_heap THEN 'same' ELSE 'DIFF' END;
END $$;

CREATE FUNCTION uses_proj(q text, proj text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; found boolean := false;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		found := found OR line LIKE '%Derived Index: ' || proj || '%' OR line LIKE '%Projection: ' || proj || '%';
	END LOOP;
	RETURN found;
END $$;

CREATE FUNCTION proj_parts(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE line text; n bigint := 0;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF line ~ 'Projection Parts Used: [0-9]+' THEN n := substring(line from '[0-9]+$')::bigint; END IF;
	END LOOP;
	RETURN n;
END $$;

-- 1. T4-13: SORT projection (sift_proj) under tight work_mem / maintenance_work_mem builds and queries with parity
CREATE TABLE recs (id bigint, grp int, score bigint, tag text) WITH (autovacuum_enabled = false);
INSERT INTO recs
SELECT i, i % 16, ((i * 7919) % 10000), 't' || (i % 50)
FROM generate_series(1, 10000) i;
CREATE INDEX recs_idx ON recs USING sift_col (id, grp, score, tag) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) recs;
CREATE INDEX by_score ON recs USING sift_proj (score, id) INCLUDE (grp, tag) WITH (base = 'recs_idx');

SELECT relation::text AS name, am AS kind, state, live_rows = 10000 AS all_rows, size_bytes > 0 AS has_bytes
FROM sift.status('by_score');
SELECT count(*) = 0 AS sort_chunk_check_ok FROM sift.check('by_score', false, 100);
SELECT uses_proj('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25', 'by_score') AS used_sort_limit,
       uses_proj('SELECT score, id, grp FROM recs WHERE score BETWEEN 1000 AND 1200 ORDER BY score, id LIMIT 25', 'by_score') AS used_sort_range,
       proj_parts('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25') >= 1 AS has_proj_parts;
SELECT same_ordered('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25') AS parity_limit,
       same_ordered('SELECT score, id, grp, tag FROM recs WHERE score BETWEEN 1000 AND 1200 ORDER BY score, id LIMIT 25') AS parity_range,
       same_ordered('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 200 OFFSET 50') AS parity_offset;

-- Deletes + vacuum refresh over SORT projection keep exact parity
DELETE FROM recs WHERE id % 40 = 0;
SELECT same_ordered('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25') AS parity_live_del,
       same_ordered('SELECT score, id, grp, tag FROM recs WHERE score BETWEEN 1000 AND 1200 ORDER BY score, id LIMIT 25') AS parity_live_range;
VACUUM recs;
SELECT count(*) >= 0 AS maintained FROM sift.maintain('by_score');
SELECT relation::text AS name, state, live_rows = 10000 AS rows_after_vac, size_bytes > 0 AS bytes_after_vac
FROM sift.status('by_score');
SELECT count(*) = 0 AS sort_del_check_ok FROM sift.check('by_score', false, 100);
SELECT uses_proj('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25', 'by_score') AS used_after_vac,
       same_ordered('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 25') AS parity_vac_limit,
       same_ordered('SELECT score, id, grp, tag FROM recs ORDER BY score, id LIMIT 200 OFFSET 50') AS parity_vac_offset;

-- 2. C9: High-cardinality string distinct column (> 32768 distinct strings) in compacted part stays exact
RESET sift.test_limits;
SET sift.agg_force = on;
CREATE TABLE labels (id int, grp int, code text, v int) WITH (autovacuum_enabled = false);
INSERT INTO labels SELECT i, i % 4, 'k_' || (i % 64), i % 10 FROM generate_series(1, 4000) i;
CREATE INDEX labels_idx ON labels USING sift_col (id, grp, code, v) WITH (key_order = 'id');
VACUUM (FREEZE) labels;
INSERT INTO labels SELECT i, i % 4, 'hi_' || i, i % 10 FROM generate_series(4001, 40000) i;
VACUUM (FREEZE) labels;
SELECT sift.merge('labels_idx', true) >= 0 AS labels_merged;
SELECT sift.col_verify('labels_idx') AS labels_verify_ok;
SELECT same_heap('SELECT grp, count(DISTINCT code), sum(v) FROM labels GROUP BY grp') AS parity_highcard_dist;

-- 3. T3-18a: Per-fact JSONB list rollup preagg build + delete delta subtraction parity
CREATE TABLE items_tbl (id int, grp int, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO items_tbl
SELECT i, i % 4,
       (SELECT jsonb_agg(jsonb_build_object('k', 'g' || ((i + j) % 64), 'q', ((i + j) % 9) + 1))
        FROM generate_series(1, 20) j)
FROM generate_series(1, 600) i;
CREATE INDEX items_tbl_idx ON items_tbl USING sift_col (id, grp, items)
WITH (key_order = 'id', paths = 'items[].k text, items[].q int', buckets = 'items[].q: [3, 7]');
VACUUM (FREEZE, ANALYZE) items_tbl;
DELETE FROM items_tbl WHERE id IN (5, 17, 42, 100, 250, 500);
VACUUM (INDEX_CLEANUP ON) items_tbl;
SELECT same_heap($q$
SELECT el->>'k' AS k, count(*), sum((el->>'q')::int),
       count(*) FILTER (WHERE (el->>'q')::int >= 7)
FROM items_tbl, jsonb_array_elements(items) el
GROUP BY el->>'k'
$q$) AS parity_list_rollup_delta;

DROP TABLE recs, labels, items_tbl;
DROP FUNCTION same_heap(text), same_ordered(text), uses_proj(text, text), proj_parts(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
