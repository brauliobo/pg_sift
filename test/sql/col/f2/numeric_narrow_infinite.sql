-- A value of numeric(p <= 18, s) is one integer leaf, but a function whose result is of a domain over that type returns its value unchecked: +-Infinity, or more digits than the typmod
-- holds, is kept as an exception of the leaf as NaN is (the heap answers for it), and neither the insert nor the build fails where PostgreSQL does not.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE DOMAIN amount_d AS numeric(10, 2);
CREATE FUNCTION amount_of(numeric) RETURNS amount_d IMMUTABLE STRICT LANGUAGE internal AS 'numeric_abs';
CREATE TABLE orders (id int, price numeric);
INSERT INTO orders VALUES (1, 2.5), (2, 'Infinity'), (3, 'NaN'), (4, 1e30), (5, -7.25);
CREATE INDEX orders_c ON orders USING sift_col (id, (amount_of(price)));
INSERT INTO orders VALUES (6, '-Infinity'), (7, 3.75), (8, -1e25);
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT id, amount_of(price) FROM orders WHERE id BETWEEN 1 AND 8 ORDER BY id;
SELECT count(*), max(amount_of(price)), min(amount_of(price)) FROM orders;
SELECT count(*) FROM orders WHERE amount_of(price) > 3;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT count(*), max(amount_of(price)), min(amount_of(price)) FROM orders;
DROP TABLE orders;
DROP FUNCTION amount_of;
DROP DOMAIN amount_d;
