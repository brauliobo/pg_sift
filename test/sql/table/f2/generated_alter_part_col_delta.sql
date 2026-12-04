-- Column deltas of a partitioned Format 2 sift_table with a stored generated column, through ALTER TABLE ADD COLUMN (with and without a default) and SET STORAGE: an UPDATE of a base
-- column of a sealed part writes the deltas of the column and of the generated column that follows it and keeps the address of the row, a row of before the ADD COLUMN reads the default,
-- an UPDATE of the added column writes a delta too. Every answer is that of the same statements on a partitioned heap.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE gap_t (id int, tenant_id int, amount int, rate int, total int GENERATED ALWAYS AS (amount * rate) STORED, note text, PRIMARY KEY (tenant_id, id))
	PARTITION BY LIST (tenant_id);
CREATE TABLE gap_t1 PARTITION OF gap_t FOR VALUES IN (1) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE gap_t2 PARTITION OF gap_t FOR VALUES IN (2) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE gap_h (id int, tenant_id int, amount int, rate int, total int GENERATED ALWAYS AS (amount * rate) STORED, note text, PRIMARY KEY (tenant_id, id))
	PARTITION BY LIST (tenant_id);
CREATE TABLE gap_h1 PARTITION OF gap_h FOR VALUES IN (1);
CREATE TABLE gap_h2 PARTITION OF gap_h FOR VALUES IN (2);
INSERT INTO gap_t (id, tenant_id, amount, rate, note) SELECT g, 1 + g % 2, g % 100, 1 + g % 3, 'n' || g FROM generate_series(1, 20000) g;
INSERT INTO gap_h (id, tenant_id, amount, rate, note) SELECT g, 1 + g % 2, g % 100, 1 + g % 3, 'n' || g FROM generate_series(1, 20000) g;
SELECT p, busy FROM unnest(ARRAY['gap_t1', 'gap_t2']) p, LATERAL sift.table_maintain(p::regclass) ORDER BY p;
CREATE TABLE gap_addr AS SELECT tenant_id, id, ctid AS addr FROM gap_t WHERE id % 100 = 0;

-- the rows of both tables, row by row: none differ
CREATE FUNCTION gap_diff() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM ((TABLE gap_t EXCEPT ALL TABLE gap_h) UNION ALL (TABLE gap_h EXCEPT ALL TABLE gap_t)) d $$;
CREATE FUNCTION gap_moved() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM gap_t t JOIN gap_addr a USING (tenant_id, id) WHERE t.ctid <> a.addr $$;

-- 1. an UPDATE of a base column of the generated one
UPDATE gap_t SET amount = amount + 7 WHERE id % 5 = 0;
UPDATE gap_h SET amount = amount + 7 WHERE id % 5 = 0;
UPDATE gap_t SET rate = 10 WHERE tenant_id = 2 AND id % 7 = 0;
UPDATE gap_h SET rate = 10 WHERE tenant_id = 2 AND id % 7 = 0;
SELECT gap_diff() AS diff, gap_moved() AS moved;
SELECT tenant_id, count(*), sum(total), sum(total) FILTER (WHERE total = amount * rate) AS consistent FROM gap_t GROUP BY 1 ORDER BY 1;

-- 2. ADD COLUMN with a default, without one, and SET STORAGE of a column the deltas write
ALTER TABLE gap_t ADD COLUMN flag_a bool NOT NULL DEFAULT true, ADD COLUMN label text;
ALTER TABLE gap_h ADD COLUMN flag_a bool NOT NULL DEFAULT true, ADD COLUMN label text;
ALTER TABLE gap_t ALTER COLUMN note SET STORAGE EXTERNAL, ALTER COLUMN label SET STORAGE MAIN;
ALTER TABLE gap_h ALTER COLUMN note SET STORAGE EXTERNAL, ALTER COLUMN label SET STORAGE MAIN;
SELECT gap_diff() AS diff, count(*) FILTER (WHERE flag_a AND label IS NULL) AS defaults FROM gap_t;
UPDATE gap_t SET flag_a = false, label = 'l' || id WHERE id % 3 = 0;
UPDATE gap_h SET flag_a = false, label = 'l' || id WHERE id % 3 = 0;
UPDATE gap_t SET note = repeat('x', 3000) || id, amount = amount + 1 WHERE id % 1000 = 1;
UPDATE gap_h SET note = repeat('x', 3000) || id, amount = amount + 1 WHERE id % 1000 = 1;
SELECT gap_diff() AS diff, gap_moved() AS moved;

-- 3. a new partition after the ADD COLUMN, rows in the write buffer, and the sealed parts again
CREATE TABLE gap_t3 PARTITION OF gap_t FOR VALUES IN (3) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE gap_h3 PARTITION OF gap_h FOR VALUES IN (3);
INSERT INTO gap_t (id, tenant_id, amount, rate, note, label) SELECT g, 3, g % 50, 2, 'm' || g, NULL FROM generate_series(1, 3000) g;
INSERT INTO gap_h (id, tenant_id, amount, rate, note, label) SELECT g, 3, g % 50, 2, 'm' || g, NULL FROM generate_series(1, 3000) g;
SELECT p, busy FROM unnest(ARRAY['gap_t1', 'gap_t2', 'gap_t3']) p, LATERAL sift.table_maintain(p::regclass) ORDER BY p;
UPDATE gap_t SET rate = rate + 1, flag_a = NOT flag_a WHERE id % 11 = 0;
UPDATE gap_h SET rate = rate + 1, flag_a = NOT flag_a WHERE id % 11 = 0;
SELECT gap_diff() AS diff, gap_moved() AS moved;
SELECT tenant_id, count(*), sum(total), count(*) FILTER (WHERE flag_a) AS flagged, count(label) AS labels, count(*) FILTER (WHERE total <> amount * rate) AS wrong
FROM gap_t GROUP BY 1 ORDER BY 1;
SET sift.enable_agg = off;
SELECT tenant_id, count(*), sum(total), count(*) FILTER (WHERE flag_a) AS flagged, count(label) AS labels FROM gap_h GROUP BY 1 ORDER BY 1;
RESET sift.enable_agg;
VACUUM gap_t;
SELECT gap_diff() AS diff, (SELECT sum(problems) FROM (SELECT count(*) AS problems FROM unnest(ARRAY['gap_t1', 'gap_t2', 'gap_t3']) p, LATERAL sift.check(p::regclass)) c) AS problems;

DROP TABLE gap_t, gap_h, gap_addr;
DROP FUNCTION gap_diff(), gap_moved();
