-- The planner's price of reading a Format 1 sift_table: a sequential scan pays for the pages the table stores, so a profile that makes pages dear does not
-- make the table's rows dear, and for the rows it builds from them, which a heap row does not cost; an index scan in an order the table does not follow pays for finding each row, which a bitmap scan, in the table's order, does not.
-- The answers of the plans the prices choose are those of a heap table.
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.enable_agg = off;

CREATE TABLE fp (id int, parent int, ts date, kind text, amount float8) USING sift_table;
INSERT INTO fp SELECT g, (g * 7919) % 60, date '2024-01-01' + g % 730, 'k' || g % 4, g * 0.5 FROM generate_series(1, 30000) g;
CREATE INDEX fp_parent ON fp (parent, ts);
CREATE UNIQUE INDEX fp_id ON fp (id);
ANALYZE fp;
CREATE TABLE fh AS SELECT * FROM fp;
CREATE INDEX fh_parent ON fh (parent, ts);
ANALYZE fh;

CREATE FUNCTION fp_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN (j->0->'Plan'->>'Total Cost')::float8;
END $$;

-- a page dearer by 99 makes the sequential scan dearer by 99 times the stored pages
SELECT fp_cost('SELECT * FROM fp') AS seq_cheap_pages \gset
SET seq_page_cost = 100;
SELECT fp_cost('SELECT * FROM fp') AS seq_dear_pages \gset
RESET seq_page_cost;
SELECT round((:seq_dear_pages - :seq_cheap_pages) / 99) = pg_relation_size('fp') / current_setting('block_size')::int AS seq_pays_stored_pages;

-- past its pages, a row of the sequential scan costs more than a heap row
SELECT fp_cost('SELECT * FROM fh') - pg_relation_size('fh') / current_setting('block_size')::int AS heap_rows \gset
SELECT :seq_cheap_pages - pg_relation_size('fp') / current_setting('block_size')::int > 2 * :heap_rows AS seq_pays_rows_built;

-- the same rows: by an index scan out of the table's order, by a bitmap scan, by an index scan in the table's order
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT fp_cost('SELECT max(amount) FROM fp WHERE parent > 0') AS index_scan_out_of_order \gset
SELECT fp_cost('SELECT max(amount) FROM fp WHERE id > 1') AS index_scan_in_order \gset
RESET enable_bitmapscan;
SET enable_indexscan = off;
SELECT fp_cost('SELECT max(amount) FROM fp WHERE parent > 0') AS bitmap_scan \gset
RESET enable_indexscan;
RESET enable_seqscan;
SELECT (current_setting('server_version_num')::int < 180000 OR :index_scan_out_of_order > 5 * :bitmap_scan) AS out_of_order_fetches_cost_more,
	   :index_scan_out_of_order > 5 * :index_scan_in_order AS in_order_fetches_cost_less;

-- a read decodes the column vectors of every column up to the last one it reads: numbers cheaply, a string by its distinct values, any other type
-- (numeric) for its whole unit, which a fetch out of the table's order pays again for each row
CREATE TABLE fw (k int, c2 int, u text, n numeric) USING sift_table;
INSERT INTO fw SELECT (g * 7919) % 30000, g, md5(g::text), g * 1.25 FROM generate_series(1, 30000) g;
CREATE INDEX fw_k ON fw (k);
ANALYZE fw;
SET enable_seqscan = off;
SET enable_indexscan = off;
SELECT fp_cost('SELECT count(*) FROM fw WHERE k < 300') AS bitmap_none \gset
SELECT fp_cost('SELECT sum(c2) FROM fw WHERE k < 300') AS bitmap_numbers \gset
SELECT fp_cost('SELECT max(u) FROM fw WHERE k < 300') AS bitmap_strings \gset
RESET enable_indexscan;
SET enable_bitmapscan = off;
SELECT fp_cost('SELECT max(u) FROM fw WHERE k < 300') AS index_strings \gset
SELECT fp_cost('SELECT sum(n) FROM fw WHERE k < 300') AS index_units \gset
RESET enable_bitmapscan;
RESET enable_seqscan;
SELECT :bitmap_strings - :bitmap_none > 5 * (:bitmap_numbers - :bitmap_none) AS bitmap_pays_distinct_strings,
	   :index_units > 5 * :index_strings AS out_of_order_fetch_pays_whole_units;

-- the plans chosen give the heap's answers
SELECT kind, count(*) AS n FROM fp WHERE parent = ANY (ARRAY (SELECT g FROM generate_series(0, 59, 5) g)) GROUP BY 1
EXCEPT ALL
SELECT kind, count(*) FROM fh WHERE parent = ANY (ARRAY (SELECT g FROM generate_series(0, 59, 5) g)) GROUP BY 1;
SET seq_page_cost = 100;
SELECT m, count(f.id) FROM generate_series(date '2024-01-01', date '2025-12-01', interval '1 month') m
LEFT JOIN fp f ON f.ts >= m AND f.ts < m + interval '1 month' AND f.parent IN (1, 2, 3) GROUP BY 1
EXCEPT ALL
SELECT m, count(f.id) FROM generate_series(date '2024-01-01', date '2025-12-01', interval '1 month') m
LEFT JOIN fh f ON f.ts >= m AND f.ts < m + interval '1 month' AND f.parent IN (1, 2, 3) GROUP BY 1;
RESET seq_page_cost;

DROP TABLE fp, fh, fw;
DROP FUNCTION fp_cost(text);
