-- LATERAL jsonb_each over a shredded map whose dictionary-coded granules are followed by granules or slabs whose element
-- columns hold nothing: all-NULL granules, the L0 slab of a later time slice, and a sift_table, serial and parallel,
-- with and without element tests. Each answers as PostgreSQL does, with no element column of an earlier granule.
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

CREATE TABLE items (id bigint, grp int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, 1, jsonb_build_object('k_' || (g % 5), 9.0) FROM generate_series(1, 20000) g;
INSERT INTO items SELECT g, 2, NULL FROM generate_series(20001, 40000) g;
CREATE INDEX items_sift ON items USING sift_col (id, grp, doc) WITH (key_order = 'grp, id', paths = 'doc.* float8');
ANALYZE items;

CREATE TABLE slices (id bigint, ts timestamptz, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO slices SELECT g, '2025-01-01', jsonb_build_object('k_' || (g % 5), 9.0) FROM generate_series(1, 20000) g;
CREATE INDEX slices_sift ON slices USING sift_col (id, ts, doc) WITH (time_slice = 'month', paths = 'doc.* float8');
INSERT INTO slices SELECT g, '2025-02-01', jsonb_build_object('z_' || (g % 3), 1.0) FROM generate_series(20001, 20010) g;
ANALYZE slices;

CREATE TABLE arrs (id bigint, grp int, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO arrs SELECT g, 1, jsonb_build_array(jsonb_build_object('kind', chr(97 + g % 3), 'qty', g % 7)) FROM generate_series(1, 20000) g;
INSERT INTO arrs SELECT g, 2, NULL FROM generate_series(20001, 40000) g;
CREATE INDEX arrs_sift ON arrs USING sift_col (id, grp, items) WITH (key_order = 'grp, id', paths = 'items[]{kind text, qty int4}');
ANALYZE arrs;

CREATE TABLE tbl (id bigint, grp int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('tbl', 'doc', 'doc.* float8') IS NOT NULL AS paths_set;
INSERT INTO tbl SELECT g, 1, jsonb_build_object('k_' || (g % 5), 9.0) FROM generate_series(1, 20000) g;
INSERT INTO tbl SELECT g, 2, NULL FROM generate_series(20001, 40000) g;
ANALYZE tbl;

CREATE TEMP TABLE cases (name text, q text);
INSERT INTO cases VALUES
	('null_tail', $q$SELECT split_part(e.key, '_', 1) AS k, count(DISTINCT t.id) AS n FROM items t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1$q$),
	('null_tail_test', $q$SELECT split_part(e.key, '_', 1) AS k, count(*) AS n FROM items t CROSS JOIN LATERAL jsonb_each(t.doc) e WHERE (e.value)::float8 > 1 GROUP BY 1$q$),
	('row_test_null_tail', $q$SELECT grp, count(*) AS n, count(*) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "a")')) AS a FROM arrs GROUP BY grp$q$),
	('slice_slab', $q$SELECT split_part(e.key, '_', 1) AS k, count(DISTINCT t.id) AS n FROM slices t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1$q$),
	('slice_slab_filtered', $q$SELECT split_part(e.key, '_', 1) AS k, count(DISTINCT t.id) AS n FROM slices t CROSS JOIN LATERAL jsonb_each(t.doc) e WHERE (t.id % 20000) = 1 OR t.ts >= '2025-02-01' GROUP BY 1$q$),
	('table_null_tail', $q$SELECT split_part(e.key, '_', 1) AS k, count(DISTINCT t.id) AS n FROM tbl t CROSS JOIN LATERAL jsonb_each(t.doc) e GROUP BY 1$q$);

SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET max_parallel_workers_per_gather = 0;
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p ORDER BY c.name;

SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT c.name, p.* FROM cases c, pg_temp.parity(c.q) p ORDER BY c.name;

DROP TABLE items, slices, arrs, tbl;
