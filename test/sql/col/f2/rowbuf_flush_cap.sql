-- SiftRowBuf flushes in CREATE INDEX and compaction before reaching rowbuf_rows / rowbuf_elems, even when maintenance_work_mem is large.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

SET maintenance_work_mem = '1GB';
SET sift.test_limits = 'rowbuf_rows=20000';

-- CREATE INDEX flushes into multiple parts at the row cap
CREATE TABLE items (id int, v int);
INSERT INTO items SELECT (i * 7919) % 50000 + 1, i % 17 FROM generate_series(1, 50000) i;
CREATE INDEX items_idx ON items USING sift_col (id, v) WITH (key_order = 'id');
SELECT count(*) > 1 AS build_multi_parts, max(nrows) <= 20000 AS build_bounded, sum(nrows) = 50000 AS build_all_rows
FROM sift._test_f2_parts('items_idx', 1, NULL);
SELECT sift._test_f2_check_keys('items_idx');

-- Compaction flushes into multiple parts at the row cap instead of aborting
SELECT done, rows_in = 50000 AS all_in, rows_out = 50000 AS all_out
FROM sift._test_f2_compact('items_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('items_idx', 1, NULL)));
SELECT count(*) > 1 AS compact_multi_parts, max(nrows) <= 20000 AS compact_bounded, sum(nrows) = 50000 AS compact_all_rows
FROM sift._test_f2_parts('items_idx', 1, NULL);
SELECT sift._test_f2_check_keys('items_idx');

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT count(*), sum(v) FROM items WHERE id BETWEEN 1 AND 50000;
RESET enable_seqscan;
RESET enable_bitmapscan;

-- Element cap also triggers flushing during CREATE INDEX and compaction on shredded array elements
SET sift.test_limits = 'rowbuf_elems=25000';
CREATE TABLE docs (id int, doc jsonb);
INSERT INTO docs SELECT (i * 7919) % 15000 + 1, jsonb_build_object('tags', jsonb_build_array(i, i + 1, i + 2, i + 3)) FROM generate_series(1, 15000) i;
CREATE INDEX docs_idx ON docs USING sift_col (id, doc) WITH (key_order = 'id', paths = 'doc.tags[] int4');
SELECT count(*) > 1 AS elem_build_multi_parts, sum(nrows) = 15000 AS elem_build_rows
FROM sift._test_f2_parts('docs_idx', 1, NULL);
SELECT done, rows_in = 15000 AS elem_all_in, rows_out = 15000 AS elem_all_out
FROM sift._test_f2_compact('docs_idx', 1, NULL,
	(SELECT array_agg(part_gen)::int8[] FROM sift._test_f2_parts('docs_idx', 1, NULL)));
SELECT count(*) > 1 AS elem_compact_multi_parts, sum(nrows) = 15000 AS elem_compact_rows
FROM sift._test_f2_parts('docs_idx', 1, NULL);
SELECT sift._test_f2_check_keys('docs_idx');

RESET sift.test_limits;
RESET maintenance_work_mem;
DROP TABLE items, docs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
