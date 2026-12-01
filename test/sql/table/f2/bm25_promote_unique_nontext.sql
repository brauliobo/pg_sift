-- Windowed sift_table BM25 promotion must keep UNIQUE keys (including NULLS NOT DISTINCT) and handle non-text columns.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE items (
	id int PRIMARY KEY,
	code text,
	num int,
	tag jsonb
) USING sift_table WITH (autovacuum_enabled = false);

CREATE UNIQUE INDEX items_code_idx ON items USING sift (code);
CREATE INDEX items_num_idx ON items USING sift (num);
CREATE INDEX items_tag_idx ON items USING sift (tag);

INSERT INTO items VALUES
	(1, 'alpha-1', 101, '{"kind": "a", "rank": 1}'),
	(2, 'alpha-2', 202, '{"kind": "b", "rank": 2}'),
	(3, NULL, 303, '{"kind": "a", "rank": 3}'),
	(4, NULL, NULL, NULL),
	(5, 'beta-5', 101, '{"kind": "c", "rank": 5}');

SELECT sift.promote('items_code_idx') >= 0 AS promoted_code,
	sift.promote('items_num_idx') >= 0 AS promoted_num,
	sift.promote('items_tag_idx') >= 0 AS promoted_tag;

CREATE TABLE items_nd (
	id int PRIMARY KEY,
	code text
) USING sift_table WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX items_nd_code_idx ON items_nd USING sift (code) NULLS NOT DISTINCT;

INSERT INTO items_nd VALUES (1, NULL), (2, 'nd-1');
SELECT sift.promote('items_nd_code_idx') >= 0 AS promoted_nd;

CREATE FUNCTION try_insert(sql_text text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE sql_text;
	RETURN false;
EXCEPTION WHEN unique_violation THEN
	RETURN true;
END $$;

SELECT try_insert('INSERT INTO items VALUES (10, ''alpha-1'', 10, ''{}'')') AS dup_code_rejected,
	try_insert('INSERT INTO items_nd VALUES (10, NULL)') AS dup_null_nd_rejected,
	try_insert('INSERT INTO items_nd VALUES (11, ''nd-1'')') AS dup_text_nd_rejected;

INSERT INTO items VALUES (6, NULL, 606, '{"kind": "d"}');
SELECT count(*) AS null_rows_kept FROM items WHERE code IS NULL;

SELECT sift.verify('items_code_idx', true),
	sift.verify('items_num_idx', true),
	sift.verify('items_tag_idx', true),
	sift.verify('items_nd_code_idx', true);

CREATE FUNCTION cnt_mode(tbl text, pred text, use_idx boolean) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('enable_seqscan', (NOT use_idx)::text, true);
	PERFORM set_config('enable_bitmapscan', use_idx::text, true);
	PERFORM set_config('sift.enable_scan', use_idx::text, true);
	EXECUTE format('SELECT count(*) FROM %I WHERE %s', tbl, pred) INTO n;
	RETURN n;
END $$;

SELECT pred,
	cnt_mode('items', pred, true) AS idx_cnt,
	cnt_mode('items', pred, true) = cnt_mode('items', pred, false) AS same
FROM unnest(ARRAY[
	'code @@> ''alpha''',
	'code @@> ''beta''',
	'num @@> ''101''',
	'num @@> ''606''',
	'tag @@> ''kind AND a''',
	'tag @@> ''rank AND 2'''
]) pred
ORDER BY pred;

SELECT cnt_mode('items_nd', 'code @@> ''nd''', true) = cnt_mode('items_nd', 'code @@> ''nd''', false) AS same_nd;

DROP FUNCTION try_insert(text), cnt_mode(text, text, boolean);
DROP TABLE items, items_nd;
DROP EXTENSION pg_sift;
