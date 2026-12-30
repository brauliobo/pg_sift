-- The relations of scripts/compat/part-fixtures.sh. Each row of `fixture` names a kind of part, the relation that holds it and the query of its rows.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION extension_sections(rel regclass, OUT part_gen int8, OUT part_id int8, OUT header_blk int8, OUT tag int4, OUT flags int4, OUT stored_len int8, OUT data bytea)
	RETURNS SETOF record AS 'pg_sift', 'sift_test_part_sections' LANGUAGE C STRICT;
CREATE TABLE fixture (name text PRIMARY KEY, rel text NOT NULL, rows text);

-- inline_page: the header page holds the whole part
CREATE TABLE inline_page (id int, label text, value_num bigint);
INSERT INTO inline_page SELECT i, 'label ' || i % 5, nullif(i * 7 % 11, 3) FROM generate_series(1, 40) i;
CREATE INDEX inline_page_idx ON inline_page USING sift_col (id, label, value_num) WITH (key_order = 'id');
INSERT INTO fixture VALUES ('inline_page', 'inline_page_idx', 'SELECT * FROM inline_page ORDER BY id');

-- streamed: sections in data pages, every kind of column the column reader decodes
CREATE TABLE streamed (id int, label text, value_num bigint, ratio float8, flag bool, note text);
INSERT INTO streamed
SELECT i, 'label ' || i % 50, nullif(i::bigint * 7919 % 100003, 3), CASE WHEN i % 9 > 0 THEN (i % 1000) / 8.0 END, i % 3 = 0, CASE WHEN i % 4 = 0 THEN md5(i::text) END
FROM generate_series(1, 3000) i;
CREATE INDEX streamed_idx ON streamed USING sift_col (id, label, value_num, ratio, flag, note) WITH (key_order = 'id');
INSERT INTO fixture VALUES ('streamed', 'streamed_idx', 'SELECT * FROM streamed ORDER BY id');

-- compressed: preaggregates in blocks of 64 KiB and sections compressed whole
CREATE TABLE compressed (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL, amount int NOT NULL);
INSERT INTO compressed SELECT i, (i - 1) / 40, i * 13 % 64, i * 17 % 1000, i * 7919 % 100003 FROM generate_series(1, 6000) i;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX compressed_idx ON compressed USING sift_col (entity_id, cat_id, metric, amount) WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric, amount)');
RESET sift.test_limits;
INSERT INTO fixture VALUES ('compressed', 'compressed_idx', 'SELECT entity_id, cat_id, metric, amount FROM compressed ORDER BY entity_id, id');

-- wide: one stream of blocks per column of a table stored in parts
DO $$
DECLARE
	cols text := (SELECT string_agg(format('c%s int NOT NULL', k), ', ' ORDER BY k) FROM generate_series(1, 39) k);
	vals text := (SELECT string_agg(format('i * %s %% 1000 + %s', k % 19 + 1, k), ', ' ORDER BY k) FROM generate_series(1, 39) k);
BEGIN
	EXECUTE format('CREATE TABLE wide (id int PRIMARY KEY, %s) USING sift_table', cols);
	EXECUTE format('INSERT INTO wide SELECT i, %s FROM generate_series(1, 600) i', vals);
END $$;
SELECT sift.promote('wide');
INSERT INTO fixture VALUES ('wide', 'wide', 'SELECT * FROM wide ORDER BY id');

-- packed: small parts of several partitions share a page
CREATE TABLE packed (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX packed_idx ON packed USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id');
SELECT sift._test_f2_split_many('packed_idx', 1, NULL, 5, 1000);
SELECT sift._test_f2_add_part('packed_idx', part_id, key_lo, 40, coalesce(key_lo, 0) + 10, part_id * 1000, 0, 1) FROM sift._test_f2_partitions('packed_idx');
SELECT sift._test_f2_pack_tails('packed_idx');
INSERT INTO fixture VALUES ('packed', 'packed_idx', NULL);

-- extent_list: extents of one block, all but one in a page of their own; no partition lists this part
CREATE TABLE extent_list (id bigint, label text, value_num bigint, set_id bigint);
CREATE INDEX extent_list_idx ON extent_list USING sift_col (id, label, value_num, set_id) WITH (key_order = 'id');
SELECT sift._test_f2_sections('extent_list_idx', false, 1, 1, 20000);
INSERT INTO fixture VALUES ('extent_list', 'extent_list_idx', NULL);
