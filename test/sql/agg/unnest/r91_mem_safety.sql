-- Unnest and preagg paths that once read memory they did not own: a dictionary map whose slots grow over granules of 10, 70, 128 and 135 keys,
-- the parallel unnest that hands its batches back to a serial rerun, fused arms over float8, int4 and text members of one array, a count(DISTINCT text)
-- a cube cannot answer, empty and NULL arrays of an integer member, a key that is dictionary-coded in some granules and raw in others, element bounds on a float8
-- member that is NULL in some elements, and a LEFT JOIN LATERAL over arrays absent from whole granules, run in parallel. Each answers as PostgreSQL does.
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

CREATE TEMP TABLE cases (name text, q text);
INSERT INTO cases VALUES
	('dict_growth_derive', $q$SELECT upper(e.key) AS k, count(*) AS n, sum(e.value::float8) AS s FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1$q$),
	('dict_growth_join', $q$SELECT coalesce(m.label, e.key) AS k, count(*) AS n FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e LEFT JOIN key_names m ON m.code = e.key GROUP BY 1$q$),
	('dict_growth_redo', $q$SELECT t.id % 5000 AS b, e.key AS k, count(*) AS n FROM growth t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1, 2$q$),
	('fused_members', $q$SELECT it.kind, count(*) AS n, sum(it.qty) AS q, sum(it.w) AS w FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text, qty int4, w float8) GROUP BY 1$q$),
	('fused_members_split', $q$SELECT x.kind, x.n, y.q FROM (SELECT it.kind, count(*) AS n FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text, w float8) GROUP BY 1) x JOIN (SELECT it.kind, sum(it.qty) AS q FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text, qty int4) GROUP BY 1) y USING (kind)$q$),
	('distinct_text_highcard', $q$SELECT grp, count(DISTINCT tag) AS n FROM arrs GROUP BY grp$q$),
	('empty_int_member', $q$SELECT a.grp, count(*) AS n, sum(it.qty) AS q FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(qty int4) WHERE a.id > 8192 GROUP BY 1$q$),
	('mixed_dict_raw_key', $q$SELECT a.tag, count(*) AS n FROM arrs a CROSS JOIN LATERAL jsonb_to_recordset(a.items) AS it(kind text) WHERE a.id % 97 = 0 OR a.id > 8192 GROUP BY 1$q$),
	('float_bound', $q$SELECT a.grp, count(*) AS n FROM arrs a WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(a.items) AS it(w float8) WHERE it.w > 2) GROUP BY 1$q$),
	('float_bound_null', $q$SELECT a.grp, count(*) AS n FROM arrs a WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(a.items) AS it(w float8) WHERE it.w > 2 OR it.w IS NULL) GROUP BY 1$q$),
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

SET work_mem = '2MB';
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p WHERE c.name LIKE 'dict_growth%' ORDER BY c.name;
RESET work_mem;

DROP TABLE growth, key_names, arrs;
