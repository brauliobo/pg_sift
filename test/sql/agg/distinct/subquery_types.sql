-- count(DISTINCT x) over the groups of a subquery: every type whose values have an exact key gives the count of the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE dst (id int, ts timestamp, n numeric);
INSERT INTO dst SELECT i, timestamp '2024-01-01' + i * interval '7 minutes', i % 9 FROM generate_series(1, 20000) i;
CREATE INDEX dst_col ON dst USING sift_col (id, ts, n);
VACUUM (FREEZE, ANALYZE) dst;
CREATE TABLE dst_q (n serial, col text, expr text);
INSERT INTO dst_q (col, expr) VALUES
	('ts', 'ts::time'), ('ts', 'ts::date'), ('ts', 'ts + interval ''1 hour'''), ('ts', 'ts::timestamptz'),
	('id', '(id % 50)::oid'), ('id', '(id % 50)::int2'), ('id', '(id % 50)::int8'), ('id', 'id % 2 = 0'),
	('id', '(id % 50)::float4'), ('id', '(id % 50)::float8'),
	('id', '(id % 50)::text'), ('id', '(id % 50)::varchar(5)'), ('id', '(id % 50)::bpchar(5)'),
	('id', 'int4send(id % 50)'), ('id', 'md5((id % 50)::text)::uuid'), ('n', 'n + 1');
CREATE FUNCTION dst_count(col text, expr text, sift text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	c bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', sift, true);
	EXECUTE format('SELECT count(DISTINCT %s) FROM (SELECT %s, count(*) FROM dst GROUP BY 1) s', expr, col) INTO c;
	RETURN c;
END $$;
EXPLAIN (COSTS OFF) SELECT count(DISTINCT ts::time) FROM (SELECT ts, count(*) FROM dst GROUP BY 1) s;
SELECT expr, dst_count(col, expr, 'on') AS sift, dst_count(col, expr, 'off') AS postgres FROM dst_q ORDER BY n;
DROP FUNCTION dst_count(text, text, text);
DROP TABLE dst, dst_q;
