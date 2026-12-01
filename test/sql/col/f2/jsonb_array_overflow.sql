-- Shredded JSONB arrays and maps with > 8192 elements overflow to heap recheck instead of aborting INSERT or CREATE INDEX.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
\set VERBOSITY terse

CREATE TABLE items (id int, doc jsonb);

CREATE INDEX items_col ON items USING sift_col (id, doc)
	WITH (key_order = 'id', paths = 'doc.items[]{k text, v int4}, doc.attrs.* int4');

INSERT INTO items VALUES
	(1, '{"items": [{"k": "a", "v": 1}, {"k": "b", "v": 2}], "attrs": {"x": 10}}'),
	(2, jsonb_build_object(
		'items', (SELECT jsonb_agg(jsonb_build_object('k', 'k' || i, 'v', i)) FROM generate_series(1, 9000) i),
		'attrs', (SELECT jsonb_object_agg('a' || i, i) FROM generate_series(1, 9000) i)
	)),
	(3, '{"items": [{"k": "c", "v": 3}], "attrs": {"y": 20}}'),
	(4, jsonb_build_object(
		'items', (SELECT jsonb_agg(jsonb_build_object('k', 'm' || i, 'v', i * 2)) FROM generate_series(1, 8193) i),
		'attrs', '{"z": 30}'::jsonb
	));

VACUUM items;
SELECT count(*) = 0 AS items_clean_after_insert FROM sift.check('items_col');

-- Build path (CREATE INDEX on existing rows with > 8192 elements)
CREATE TABLE events (id int, doc jsonb);
INSERT INTO events SELECT id, doc FROM items;
CREATE INDEX events_col ON events USING sift_col (id, doc)
	WITH (key_order = 'id', paths = 'doc.items[]{k text, v int4}, doc.attrs.* int4');
SELECT count(*) = 0 AS events_clean_after_build FROM sift.check('events_col');

-- Query parity: sift index / aggregate vs seqscan
CREATE FUNCTION check_parity(OUT len_match bool, OUT elem_match bool, OUT exists_match bool, OUT map_match bool)
LANGUAGE plpgsql AS $$
DECLARE
	idx_len jsonb;
	seq_len jsonb;
	idx_elem jsonb;
	seq_elem jsonb;
	idx_exists jsonb;
	seq_exists jsonb;
	idx_map jsonb;
	seq_map jsonb;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_bitmapscan = on;
	SET LOCAL sift.enable_agg = on;

	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, jsonb_array_length(doc->''items'')) ORDER BY id) FROM items' INTO idx_len;
	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, c, s) ORDER BY id) FROM (SELECT id, count(*) c, sum((e->>''v'')::bigint) s FROM items, jsonb_array_elements(doc->''items'') e GROUP BY id) t' INTO idx_elem;
	EXECUTE 'SELECT jsonb_agg(id ORDER BY id) FROM items WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(doc->''items'') e WHERE (e->>''k'') = ''k8500'' OR (e->>''k'') = ''a'')' INTO idx_exists;
	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, (doc->''attrs''->>''a8999'')::int, (doc->''attrs''->>''x'')::int) ORDER BY id) FROM items' INTO idx_map;

	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_agg = off;

	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, jsonb_array_length(doc->''items'')) ORDER BY id) FROM items' INTO seq_len;
	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, c, s) ORDER BY id) FROM (SELECT id, count(*) c, sum((e->>''v'')::bigint) s FROM items, jsonb_array_elements(doc->''items'') e GROUP BY id) t' INTO seq_elem;
	EXECUTE 'SELECT jsonb_agg(id ORDER BY id) FROM items WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(doc->''items'') e WHERE (e->>''k'') = ''k8500'' OR (e->>''k'') = ''a'')' INTO seq_exists;
	EXECUTE 'SELECT jsonb_agg(jsonb_build_array(id, (doc->''attrs''->>''a8999'')::int, (doc->''attrs''->>''x'')::int) ORDER BY id) FROM items' INTO seq_map;

	len_match := idx_len = seq_len;
	elem_match := idx_elem = seq_elem;
	exists_match := idx_exists = seq_exists;
	map_match := idx_map = seq_map;
END
$$;

SELECT * FROM check_parity();

-- Direct read checks on overflowed rows
SELECT id, jsonb_array_length(doc->'items') AS arr_len FROM items ORDER BY id;
SELECT count(*) AS matching_rows FROM items WHERE EXISTS (
	SELECT 1 FROM jsonb_array_elements(doc->'items') e WHERE (e->>'k') = 'k9000'
);

DROP FUNCTION check_parity();
DROP TABLE events;
DROP TABLE items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
