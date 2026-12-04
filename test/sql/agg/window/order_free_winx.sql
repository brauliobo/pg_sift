-- A window over a partition with no ORDER BY whose functions SiftWinx runs (a numeric, a FILTER, a variance): every row of a partition is a peer, so an aggregate over the
-- RANGE frame, rank and dense_rank do not depend on the order of its rows and Sift Window serves the statement; row_number, LAG and a ROWS frame do, and keep the normal plan.
-- Every result is compared with the plan without the pushdown.
SET client_min_messages = warning;
SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;
CREATE TABLE wx (id int, grp int, ts int, v int, m numeric(10,2)) WITH (autovacuum_enabled = false);
INSERT INTO wx SELECT i, (i * 7919) % 13, (i * 31) % 97, CASE WHEN i % 9 = 0 THEN NULL ELSE i % 50 END, CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 977) / 7.0 END
FROM generate_series(1, 300) i;
CREATE INDEX wx_col ON wx USING sift_col (id, grp, ts, v, m);
VACUUM ANALYZE wx;
RESET client_min_messages;
CREATE FUNCTION wx_check(q text) RETURNS TABLE (window_node bool, same bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text;
BEGIN
	window_node := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP window_node := window_node OR l LIKE '%Sift Window%'; END LOOP;
	EXECUTE format('SELECT md5(string_agg(t::text, %L ORDER BY t::text)) FROM (%s) t', '|', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT md5(string_agg(t::text, %L ORDER BY t::text)) FROM (%s) t', '|', q) INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;
SELECT q AS query, (wx_check(q)).* FROM (VALUES
	('SELECT id, grp, sum(m) OVER (PARTITION BY grp), avg(m) OVER (PARTITION BY grp) FROM wx'),
	('SELECT id, grp, min(m) OVER w, max(m) OVER w, count(m) OVER w, rank() OVER w, dense_rank() OVER w FROM wx WINDOW w AS (PARTITION BY grp)'),
	('SELECT id, grp, stddev_samp(v) OVER (PARTITION BY grp), var_pop(m) OVER (PARTITION BY grp) FROM wx'),
	('SELECT id, grp, count(*) FILTER (WHERE v > 10) OVER (PARTITION BY grp), sum(v) FILTER (WHERE ts < 50) OVER (PARTITION BY grp) FROM wx'),
	('SELECT id, grp, row_number() OVER (PARTITION BY grp), sum(m) OVER (PARTITION BY grp) FROM wx'),
	('SELECT id, grp, lag(m) OVER (PARTITION BY grp) FROM wx'),
	('SELECT id, grp, sum(m) OVER (PARTITION BY grp ROWS UNBOUNDED PRECEDING) FROM wx')) z(q) ORDER BY 1;
DROP FUNCTION wx_check(text);
DROP TABLE wx;
