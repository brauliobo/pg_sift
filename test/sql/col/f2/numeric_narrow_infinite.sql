-- A value of numeric(p, s) is one integer leaf (p <= 18) or two (p <= 38), but a function whose result is of a domain over that type returns its value unchecked: +-Infinity, more
-- digits than the typmod holds or another scale is kept as an exception of the leaf with the number as its payload (a NaN has none), and every read of the index answers as the heap does.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE DOMAIN amount_d AS numeric(10, 2);
CREATE DOMAIN wide_d AS numeric(30, 2);
CREATE FUNCTION amount_of(numeric) RETURNS amount_d IMMUTABLE STRICT LANGUAGE internal AS 'numeric_uplus';
CREATE FUNCTION wide_of(numeric) RETURNS wide_d IMMUTABLE STRICT LANGUAGE internal AS 'numeric_uplus';
CREATE TABLE orders (id int, price numeric);
INSERT INTO orders VALUES (1, 2.5), (2, 'Infinity'), (3, 'NaN'), (4, 1e30), (5, -7.25), (6, 1.234), (7, 12.50);
CREATE INDEX orders_c ON orders USING sift_col (id, (amount_of(price)), (wide_of(price)));
INSERT INTO orders VALUES (8, '-Infinity'), (9, 3.75), (10, -1e25), (11, 0.001), (12, 99999999.99), (13, 12345678901234567.89), (14, 1e40);
-- the index answers each statement, the heap the same statement after it
CREATE FUNCTION answers(q text, OUT n int, OUT via_index text, OUT same boolean) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE
	i text;
	h text;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexscan = on;
	SET LOCAL enable_indexonlyscan = on;
	SET LOCAL sift.enable_agg = on;
	EXECUTE format('SELECT string_agg(x::text, '' '' ORDER BY x::text) FROM (%s) x', q) INTO i;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT string_agg(x::text, '' '' ORDER BY x::text) FROM (%s) x', q) INTO h;
	RETURN QUERY SELECT 0, i, i IS NOT DISTINCT FROM h;
END $$;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT id FROM orders WHERE amount_of(price) > 3;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT k.n, a.via_index, a.same FROM (VALUES
	(1, 'SELECT id, amount_of(price), wide_of(price) FROM orders WHERE id BETWEEN 1 AND 14'),
	(2, 'SELECT id FROM orders WHERE amount_of(price) > 3'),
	(3, 'SELECT id FROM orders WHERE amount_of(price) < 0'),
	(4, 'SELECT id FROM orders WHERE amount_of(price) <= -7.25'),
	(5, 'SELECT id FROM orders WHERE amount_of(price) = ''-Infinity'''),
	(6, 'SELECT id FROM orders WHERE amount_of(price) = ''Infinity'''),
	(7, 'SELECT id FROM orders WHERE amount_of(price) = 1e30'),
	(8, 'SELECT id FROM orders WHERE amount_of(price) = 1.234'),
	(9, 'SELECT id FROM orders WHERE amount_of(price) = 2.5'),
	(10, 'SELECT id FROM orders WHERE amount_of(price) IN (1.234, 3.75, 12345678901234567.89)'),
	(11, 'SELECT id FROM orders WHERE amount_of(price) >= 1e17'),
	(12, 'SELECT id FROM orders WHERE amount_of(price) = ''NaN'''),
	(13, 'SELECT id FROM orders WHERE wide_of(price) > 1e20'),
	(14, 'SELECT id FROM orders WHERE wide_of(price) = 1.234'),
	(15, 'SELECT count(*), min(amount_of(price)), max(amount_of(price)) FROM orders WHERE id <> 3'),
	(16, 'SELECT sum(amount_of(price)) FROM orders WHERE id NOT IN (2, 3, 8)'),
	(17, 'SELECT amount_of(price), count(*) FROM orders GROUP BY 1'),
	(18, 'SELECT count(*) FROM orders WHERE amount_of(price) > 3'),
	(19, 'SELECT id FROM orders WHERE wide_of(price) = ''-Infinity'''),
	(20, 'SELECT id FROM orders WHERE wide_of(price) = ''Infinity'''),
	(21, 'SELECT id FROM orders WHERE wide_of(price) = ''NaN'''),
	(22, 'SELECT id FROM orders WHERE wide_of(price) = 1e40'),
	(23, 'SELECT id FROM orders WHERE wide_of(price) < 0'),
	(24, 'SELECT id FROM orders WHERE wide_of(price) >= 1e35')
) k(n, q), answers(k.q) a ORDER BY k.n;
-- UPDATE transitions between finite and non-fitting values (Infinity, -Infinity, NaN, out-of-range)
UPDATE orders SET price = 'Infinity' WHERE id = 1;
UPDATE orders SET price = '-Infinity' WHERE id = 5;
UPDATE orders SET price = 'NaN' WHERE id = 7;
UPDATE orders SET price = 1e40 WHERE id = 9;
UPDATE orders SET price = 42.25 WHERE id = 8;
SELECT k.n, a.via_index, a.same FROM (VALUES
	(25, 'SELECT id, amount_of(price), wide_of(price) FROM orders WHERE id IN (1, 5, 7, 8, 9)'),
	(26, 'SELECT id FROM orders WHERE amount_of(price) = ''Infinity'''),
	(27, 'SELECT id FROM orders WHERE amount_of(price) = ''-Infinity'''),
	(28, 'SELECT id FROM orders WHERE amount_of(price) = ''NaN'''),
	(29, 'SELECT id FROM orders WHERE amount_of(price) = 1e40'),
	(30, 'SELECT id FROM orders WHERE wide_of(price) = ''Infinity'''),
	(31, 'SELECT id FROM orders WHERE wide_of(price) = ''-Infinity'''),
	(32, 'SELECT id FROM orders WHERE wide_of(price) = ''NaN'''),
	(33, 'SELECT id FROM orders WHERE wide_of(price) = 1e40'),
	(34, 'SELECT id FROM orders WHERE amount_of(price) = 42.25'),
	(35, 'SELECT id FROM orders WHERE wide_of(price) = 42.25')
) k(n, q), answers(k.q) a ORDER BY k.n;
-- Rebuild index with Infinity, -Infinity, NaN, and out-of-range values already in the heap
DROP INDEX orders_c;
CREATE INDEX orders_c ON orders USING sift_col (id, (amount_of(price)), (wide_of(price)));
SELECT k.n, a.via_index, a.same FROM (VALUES
	(36, 'SELECT id FROM orders WHERE amount_of(price) = ''Infinity'''),
	(37, 'SELECT id FROM orders WHERE amount_of(price) = ''-Infinity'''),
	(38, 'SELECT id FROM orders WHERE amount_of(price) = ''NaN'''),
	(39, 'SELECT id FROM orders WHERE amount_of(price) = 1e40'),
	(40, 'SELECT id FROM orders WHERE wide_of(price) = ''Infinity'''),
	(41, 'SELECT id FROM orders WHERE wide_of(price) = ''-Infinity'''),
	(42, 'SELECT id FROM orders WHERE wide_of(price) = ''NaN'''),
	(43, 'SELECT id FROM orders WHERE wide_of(price) = 1e40')
) k(n, q), answers(k.q) a ORDER BY k.n;
DROP TABLE orders;
-- a column of the domain holds such values too: an aggregate reads them as the datums they are, from the parts and from the rows written since
CREATE TABLE amounts (id int, amt amount_d) WITH (autovacuum_enabled = off);
INSERT INTO amounts SELECT g, amount_of((ARRAY[2.5, 'Infinity', 'NaN', 1e30, -7.25, 1.234, '-Infinity', NULL]::numeric[])[g % 8 + 1]) FROM generate_series(1, 40) g;
CREATE INDEX amounts_c ON amounts USING sift_col (id, amt);
INSERT INTO amounts SELECT g, amount_of((ARRAY[3.75, '-Infinity', 1e30, NULL, 'NaN', 0.001]::numeric[])[g % 6 + 1]) FROM generate_series(41, 52) g;
SELECT k.n, a.via_index, a.same FROM (VALUES
	(19, 'SELECT count(amt), min(amt), max(amt), sum(amt) FROM amounts'),
	(20, 'SELECT count(amt), min(amt), max(amt), sum(amt) FROM amounts WHERE amt IS DISTINCT FROM ''NaN'''),
	(21, 'SELECT amt, count(*) FROM amounts GROUP BY 1')
) k(n, q), answers(k.q) a ORDER BY k.n;
VACUUM amounts;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT count(amt), min(amt), max(amt), sum(amt) FROM amounts;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT k.n, a.via_index, a.same FROM (VALUES
	(22, 'SELECT count(amt), min(amt), max(amt), sum(amt) FROM amounts'),
	(23, 'SELECT count(amt), min(amt), max(amt), sum(amt) FROM amounts WHERE id % 8 NOT IN (1, 2, 6) AND id <= 40'),
	(24, 'SELECT amt, count(*) FROM amounts GROUP BY 1'),
	(25, 'SELECT id, amt FROM amounts WHERE id < 20')
) k(n, q), answers(k.q) a ORDER BY k.n;
DROP TABLE amounts;
DROP FUNCTION answers, amount_of, wide_of;
DROP DOMAIN amount_d, wide_d;
