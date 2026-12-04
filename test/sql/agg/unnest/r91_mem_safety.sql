-- Unnest and preagg paths that once read memory they did not own: a dictionary map whose slots grow over granules of 10, 70, 128 and 135 keys,
-- the threaded unnest that hands its batches back to a serial rerun when its groups outgrow the stream, fused arms that read one jsonb_each value as float8 and as int4,
-- a count(DISTINCT text) a cube answers from its sets or from its dimension, empty and NULL arrays of an integer member, a key that is dictionary-coded in some granules
-- and raw in others, jsonpath bounds on a float8 member that is NULL in some elements, and a LEFT JOIN LATERAL over arrays absent from whole granules, run in parallel.
-- Each answers as PostgreSQL does.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET jit = off;

CREATE FUNCTION pg_temp.parity(q text) RETURNS TABLE (sift bool, same bool) LANGUAGE plpgsql AS $$
DECLARE
	plan text;
	a text;
	b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	sift := false;
	FOR plan IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP
		sift := sift OR plan LIKE '%Sift Aggregate%';
	END LOOP;
	EXECUTE format('SELECT string_agg(r::text, %L ORDER BY r::text) FROM (%s) r', ';', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT string_agg(r::text, %L ORDER BY r::text) FROM (%s) r', ';', q) INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b AND a IS NOT NULL;
	RETURN NEXT;
END $$;

-- granules of 8192 rows: 10, 70, 128 and 135 distinct keys
CREATE TABLE growth (id bigint, grp int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO growth SELECT g, g % 4,
	jsonb_build_object('k_' || (g % (CASE (g - 1) / 8192 WHEN 0 THEN 10 WHEN 1 THEN 70 WHEN 2 THEN 128 ELSE 135 END)), (g % 7)::float8)
FROM generate_series(1, 32768) g;
CREATE INDEX growth_sift ON growth USING sift_col (id, grp, doc) WITH (paths = 'doc.* float8');
CREATE TABLE key_names (code text, label text) WITH (autovacuum_enabled = false);
INSERT INTO key_names SELECT 'k_' || g, 'label ' || (g % 9) FROM generate_series(0, 140) g;
VACUUM (FREEZE, ANALYZE) growth;
ANALYZE key_names;

-- the members of one array as float8, int4 and text; arrays NULL or empty in whole granules and rows in the slab; a key raw in its first granule
CREATE TABLE arrs (id bigint, grp int, items jsonb, tag text) WITH (autovacuum_enabled = false);
INSERT INTO arrs SELECT g, g % 5,
	CASE WHEN g BETWEEN 8193 AND 16384 THEN NULL WHEN g BETWEEN 16385 AND 20000 THEN '[]'::jsonb
		ELSE jsonb_build_array(jsonb_build_object('kind', chr(97 + g % 3), 'qty', g % 7, 'w', (g % 11) / 2.0),
			jsonb_build_object('kind', chr(100 + g % 2), 'qty', g % 3, 'w', CASE WHEN g % 13 = 0 THEN NULL ELSE 1.5 END)) END,
	CASE WHEN g <= 8192 THEN md5(g::text) ELSE 't' || (g % 6) END
FROM generate_series(1, 32768) g;
CREATE INDEX arrs_sift ON arrs USING sift_col (id, grp, items, tag)
	WITH (paths = 'items[]{kind text, qty int4, w float8}');
INSERT INTO arrs SELECT g, g % 5, jsonb_build_array(jsonb_build_object('kind', 'z', 'qty', 1, 'w', 0.5)), 't1' FROM generate_series(32769, 32800) g;
VACUUM (FREEZE, ANALYZE) arrs;
-- the same arrays under a key of a document, whose jsonpath tests bound the float8 member
CREATE TABLE docs WITH (autovacuum_enabled = false) AS SELECT id, grp, jsonb_build_object('items', items) AS doc FROM arrs;
CREATE INDEX docs_sift ON docs USING sift_col (id, grp, doc) WITH (paths = 'doc.items[]{kind text, qty int4, w float8}');
VACUUM (FREEZE, ANALYZE) docs;

-- count(DISTINCT tag): from the sets of distinct values of the automatic cubes, and from the declared cube whose dimensions are grp and tag (no sets: the keys of its cells)
CREATE TABLE dist_auto (id int, grp int, tag text, pad text) WITH (autovacuum_enabled = false);
INSERT INTO dist_auto SELECT i, i % 4, CASE WHEN i % 10 = 0 THEN NULL ELSE 'tag ' || (i % 7) END, md5(i::text) || md5((i + 1)::text) FROM generate_series(1, 32768) i;
CREATE TABLE dist_decl AS SELECT * FROM dist_auto;
CREATE INDEX dist_auto_col ON dist_auto USING sift_col (id, grp, tag, pad) WITH (key_order = 'id');
CREATE INDEX dist_decl_col ON dist_decl USING sift_col (id, grp, tag, pad) WITH (key_order = 'id', preagg = 'cube(grp: id; tag: id)');
VACUUM (FREEZE, ANALYZE) dist_auto;
VACUUM (FREEZE, ANALYZE) dist_decl;

CREATE FUNCTION pg_temp.explain_has(q text, pattern text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		IF l ~ pattern THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE TEMP TABLE cases (name text, q text);
INSERT INTO cases VALUES
	('dict_growth_derive', $q$SELECT t.grp, upper(e.key) AS k, count(*) AS n, sum(e.value::float8) AS s FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1, 2$q$),
	('dict_growth_join', $q$SELECT e.key, m.label, count(*) AS n, sum(e.value::float8) AS s FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e LEFT JOIN key_names m ON m.code = e.key GROUP BY 1, 2$q$),
	('dict_growth_redo', $q$SELECT t.id, t.grp, e.key AS k, count(*) AS n, sum(e.value::float8) AS s FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1, 2, 3$q$),
	('fused_members', $q$SELECT it.kind, count(*) AS n, sum(it.qty) AS q, sum(it.w) AS w FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text, qty int4, w float8) GROUP BY 1$q$),
	('fused_value_casts', $q$SELECT 'f' AS arm, e.key, count(*) AS n, sum(e.value::float8) AS q FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 2 UNION ALL SELECT 'i', e.key, count(*), sum(e.value::int4) FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 2$q$),
	('distinct_text_highcard', $q$SELECT grp, count(DISTINCT tag) AS n FROM arrs GROUP BY grp$q$),
	('distinct_text_sets', $q$SELECT grp, count(DISTINCT tag) AS n FROM dist_auto GROUP BY grp$q$),
	('distinct_text_dim', $q$SELECT grp, count(DISTINCT tag) AS n, count(*) AS r FROM dist_decl GROUP BY grp$q$),
	('distinct_text_dim_all', $q$SELECT count(DISTINCT tag) AS n FROM dist_decl WHERE grp <> 2$q$),
	('empty_int_member', $q$SELECT a.grp, count(*) AS n, sum(it.qty) AS q FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(qty int4) WHERE a.id > 8192 GROUP BY 1$q$),
	('mixed_dict_raw_key', $q$SELECT a.tag, count(*) AS n FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text) WHERE a.id % 97 = 0 OR a.id > 8192 GROUP BY 1$q$),
	('float_bound', $q$SELECT grp, count(*) AS n FROM docs WHERE doc @? '$.items[*] ? (@.w >= 3)' GROUP BY 1$q$),
	('float_bound_null', $q$SELECT grp, count(*) AS n FROM docs WHERE jsonb_path_exists(doc, '$.items[*] ? (@.w >= 3 || @.w == null)') GROUP BY 1$q$),
	('left_lateral_empty', $q$SELECT a.grp, count(*) AS n, count(it.kind) AS k, round(coalesce(sum(it.w), 0)::numeric, 2) AS w FROM arrs a LEFT JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text, w float8) ON true GROUP BY 1$q$);

SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET max_parallel_workers_per_gather = 0;
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p ORDER BY c.name;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p ORDER BY c.name;

-- the threads of the node itself (no Gather): work_mem holds two of them; at 26MB the groups of dict_growth_redo outgrow their stream and the scan reruns the batches
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
SET work_mem = '64MB';
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p WHERE c.name LIKE 'dict_growth%' ORDER BY c.name;
SET work_mem = '26MB';
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p WHERE c.name = 'dict_growth_redo';
RESET work_mem;

SET max_parallel_workers_per_gather = 0;
SELECT c.name, pg_temp.explain_has(c.q, ' [1-9][0-9]* answered from stored aggregates') AS cubes FROM cases c WHERE c.name LIKE 'distinct_text_%' ORDER BY c.name;
SELECT pg_temp.explain_has(q, 'Shared Scan Role: Consumer') AS fused FROM cases WHERE name = 'fused_value_casts';

DROP TABLE growth, key_names, arrs, docs, dist_auto, dist_decl;
