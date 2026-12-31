-- Every kind of scan the Vulkan path takes: the rows of the device are the rows of the CPU, and the device ran. The second half is checked only where a device is promised,
-- PGOPTIONS='-c gpu_test.required=on': elsewhere the test compares the rows and prints the same.
SET client_min_messages = error;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET sift.gpu_min_rows = 1;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- i: a sequence, k and k2: small keys, wide: a key of many values, v: signed, big: sums past 64 bits, n and nk: NULLs, void: all NULL, m: numeric, f: float, s: text
CREATE TABLE items (i int, k int, k2 smallint, wide int, v int, big bigint, n int, nk int, void int, m numeric(12,2), f float8, s text, d date, t timestamp, b bool)
	WITH (autovacuum_enabled = false);
INSERT INTO items
SELECT i, i % 40 - 20, i % 7, hashint4(i) & 16383, (i * 7919) % 100003 - 50000, 9223372036854775000 - i::bigint * 1000003, CASE WHEN i % 3 = 0 THEN NULL ELSE i % 1000 - 500 END,
       CASE WHEN i % 5 = 0 THEN NULL ELSE i % 5 END, NULL, ((i::bigint * 37) % 1000000 - 500000)::numeric / 100, (hashint4(i) % 1000) / 8.0,
       CASE WHEN i % 11 = 0 THEN NULL ELSE 'tag' || i % 6 END, DATE '2000-01-01' + (i * 13) % 900, TIMESTAMP '1999-12-31' + (i % 5000) * INTERVAL '1 hour', hashint4(i) & 1 = 0
FROM generate_series(1, 50000) i;
CREATE INDEX items_col ON items USING sift_col (i, k, k2, wide, v, big, n, nk, void, m, f, s, d, t, b);
VACUUM (FREEZE, ANALYZE) items;
CREATE TABLE stored (LIKE items) USING sift_table;
INSERT INTO stored SELECT * FROM items;
VACUUM (FREEZE, ANALYZE) stored;
CREATE TABLE keyed (id int, v int, r int) WITH (autovacuum_enabled = false);
INSERT INTO keyed SELECT i, i % 1000, hashint4(i) FROM generate_series(1, 50000) i;
CREATE INDEX keyed_col ON keyed USING sift_col (id, v, r) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) keyed;

CREATE FUNCTION gpu_line(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ '^ *GPU: ' THEN RETURN regexp_replace(l, '^ *GPU: ', ''); END IF;
	END LOOP;
	RETURN 'no line';
END $$;

-- ok, or what differs: the rows, or a scan that should have run on the device and did not (kernel cpu: the device does not take it)
CREATE FUNCTION verdict(q text, kernel text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d bigint; g text;
BEGIN
	SET LOCAL sift.gpu = on;
	EXECUTE format('CREATE TEMP TABLE r_on AS SELECT x::text AS r FROM (%s) x', q);
	g := gpu_line(q);
	SET LOCAL sift.gpu = off;
	EXECUTE format('CREATE TEMP TABLE r_off AS SELECT x::text AS r FROM (%s) x', q);
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	DROP TABLE r_on, r_off;
	IF d <> 0 THEN RETURN d || ' rows differ'; END IF;
	IF current_setting('gpu_test.required', true) = 'on' AND kernel <> 'cpu' AND g !~ (kernel || ' kernel') THEN RETURN 'not on the device: ' || g; END IF;
	RETURN 'ok';
END $$;

CREATE TABLE cases (id serial, kind text, kernel text, q text, of_table text);
INSERT INTO cases (kind, kernel, q) VALUES
	('count and sums', 'ungrouped', 'SELECT count(*), sum(v), avg(v), min(v), max(v) FROM items'),
	('sum past 64 bits', 'ungrouped', 'SELECT sum(big), avg(big), min(big), max(big) FROM items'),
	('negative sum past 64 bits', 'ungrouped', 'SELECT sum(big), sum(m) FROM items WHERE v < 0'),
	('numeric', 'ungrouped', 'SELECT sum(m), avg(m), min(m), max(m), count(m) FROM items WHERE v > -40000'),
	('numeric filter', 'cpu', 'SELECT sum(m), count(m) FROM items WHERE m > -4000.25 AND m <= 100.5'),
	('floats', 'ungrouped', 'SELECT sum(f), avg(f), min(f), max(f) FROM items WHERE f < 100.5'),
	('NULLs', 'ungrouped', 'SELECT count(n), sum(n), min(n), max(n), avg(n), count(*) FROM items'),
	('only NULLs', 'ungrouped', 'SELECT count(void), sum(void), min(void), avg(void), count(*) FROM items'),
	('no row passes', 'ungrouped', 'SELECT count(*), sum(v), min(v), sum(m), sum(f) FROM items WHERE v > 0 AND v < 0'),
	('NULL tests', 'ungrouped', 'SELECT count(*), sum(v) FROM items WHERE n IS NULL AND nk IS NOT NULL'),
	('IN list', 'ungrouped', 'SELECT count(*), sum(v) FROM items WHERE k IN (-20, -3, 0, 19) AND k2 <> 4'),
	('FILTER', 'ungrouped', 'SELECT count(*) FILTER (WHERE n > 0), sum(v) FILTER (WHERE k < 0), sum(v) FROM items'),
	('text filter', 'ungrouped', 'SELECT count(*), sum(v) FROM items WHERE s = ''tag3'''),
	('text filter, not equal', 'ungrouped', 'SELECT count(*), sum(v) FROM items WHERE s <> ''tag3'''),
	('date and time filters', 'ungrouped', 'SELECT count(*), min(t), max(d) FROM items WHERE d >= DATE ''2000-06-01'' AND t < TIMESTAMP ''2000-03-01'''),
	('dense key', 'dense', 'SELECT k, count(*), sum(v), sum(big), sum(m), min(n), max(f) FROM items GROUP BY k'),
	('dense key with NULL', 'dense', 'SELECT nk, count(*), sum(n), avg(n) FROM items GROUP BY nk'),
	('two dense keys', 'dense', 'SELECT k, k2, count(*), sum(v) FROM items WHERE v < 1000 GROUP BY k, k2'),
	('dense groups of only NULLs', 'dense', 'SELECT k2, count(void), sum(void), max(void) FROM items GROUP BY k2'),
	('groups without a passing row', 'dense', 'SELECT k, count(*), sum(v) FROM items WHERE k < -10 AND v > 0 GROUP BY k'),
	('boolean key', 'dense', 'SELECT b, count(*), sum(v) FROM items GROUP BY b'),
	('text key', 'dense', 'SELECT s, count(*), sum(v) FROM items GROUP BY s'),
	('date key', 'dense', 'SELECT d, count(*), sum(m) FROM items GROUP BY d'),
	('many groups', 'hash', 'SELECT wide, n, count(*), sum(v), sum(big), min(m), max(f) FROM items GROUP BY wide, n'),
	('sparse key', 'hash', 'SELECT big, count(*), sum(v) FROM items GROUP BY big'),
	('time bin key', 'hash', 'SELECT date_bin(''7 days'', t, TIMESTAMP ''2001-01-01''), count(*), sum(v) FROM items GROUP BY 1'),
	('best groups', 'hash', 'SELECT big, count(*) FROM items GROUP BY big ORDER BY 1 DESC LIMIT 7'),
	('distinct values', 'hash', 'SELECT count(DISTINCT n) FROM items'),
	('distinct values of dense groups', 'dense', 'SELECT k, count(DISTINCT v), sum(v) FROM items GROUP BY k'),
	('top rows', 'top-N', 'SELECT i, v FROM items WHERE k > 0 ORDER BY v DESC LIMIT 25'),
	('top rows, NULLs first', 'top-N', 'SELECT n FROM items ORDER BY n NULLS FIRST LIMIT 25');
UPDATE cases SET of_table = CASE WHEN kind LIKE 'text filter%' OR kernel = 'top-N' OR kind = 'date key' THEN 'cpu' ELSE kernel END;
SELECT c.kind, verdict(c.q, c.kernel) AS index, verdict(replace(c.q, ' items', ' stored'), c.of_table) AS "table" FROM cases c ORDER BY c.id;

-- the keys of an IN list in granules that are not neighbours: the device reads each run of granules
SELECT n, verdict(format('SELECT count(*), sum(v), max(id) FROM keyed WHERE id IN (%s)', (SELECT string_agg((1 + i * 49999 / n)::text, ', ') FROM generate_series(0, n) i)), 'ungrouped') AS runs
FROM unnest(ARRAY[1, 2, 5, 40]) n ORDER BY n;

-- a top-N over more than eight granules starts with a sample of eight, whose N-th best row bounds the rest: the sample holds exactly N rows that pass, in both
-- orders of their values, and a better one is in a granule outside it (rows 35000 and 36000)
CREATE TABLE sampled (id int, f int, v int) WITH (autovacuum_enabled = false);
INSERT INTO sampled
SELECT i, CASE WHEN i IN (100, 200, 35000) THEN 1 WHEN i IN (300, 400, 36000) THEN 3 ELSE (i % 2) * 4 END,
       CASE WHEN i IN (100, 400) THEN 10 WHEN i IN (200, 300) THEN 1 WHEN i IN (35000, 36000) THEN 5 WHEN i % 20000 = 0 THEN NULL ELSE hashint4(i) % 1000 END
FROM generate_series(1, 80000) i;	-- more than the eight granules of the sample
CREATE INDEX sampled_col ON sampled USING sift_col (id, f, v);
VACUUM (FREEZE, ANALYZE) sampled;
SELECT o AS "order", verdict(format('SELECT v FROM sampled WHERE f = 1 ORDER BY v %s LIMIT 2', o), 'top-N') AS first, verdict(format('SELECT v FROM sampled WHERE f = 3 ORDER BY v %s LIMIT 2', o), 'top-N') AS second,
       verdict(format('SELECT v FROM sampled ORDER BY v %s LIMIT 25', o), 'top-N') AS every_row
FROM unnest(ARRAY['ASC', 'ASC NULLS FIRST', 'DESC', 'DESC NULLS LAST']) WITH ORDINALITY x(o, n) ORDER BY n;

-- rows deleted, updated and not in a part yet: the CPU reads what the device cannot, into the same groups
DELETE FROM items WHERE i % 101 = 0;
UPDATE items SET v = -v WHERE i % 997 = 0;
INSERT INTO items SELECT i, 77, 1, i, -i, -9223372036854775000, NULL, NULL, NULL, -1, -1, 'new', DATE '2010-01-01', TIMESTAMP '2010-01-01', NULL FROM generate_series(60001, 60300) i;
SELECT c.kind, verdict(c.q, 'cpu') AS changed FROM cases c WHERE verdict(c.q, 'cpu') <> 'ok' ORDER BY c.id;

-- no such device: the rows of the CPU and the reason
SET sift.gpu_device = 'no such device';
SELECT count(*) FILTER (WHERE verdict(c.q, 'cpu') <> 'ok') AS differ FROM cases c;
SET sift.gpu = on;
SELECT gpu_line('SELECT k, sum(v) FROM items GROUP BY k') ~ '^not used \(' AS says_why;

DROP FUNCTION verdict(text, text), gpu_line(text);
DROP TABLE cases, items, stored, keyed, sampled;
