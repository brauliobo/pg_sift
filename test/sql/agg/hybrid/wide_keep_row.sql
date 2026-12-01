-- Sift Hybrid Scan Direction B (keep_row): wide 32-column scan under tight work_mem and large work_mem.
-- Verifies pre-grow budget check triggers need_heap before doubling vals/nulls past work_mem / 2,
-- keeps huge work_mem safe, and preserves exact 32-column result parity vs sift.enable_agg = off and sift.enable_scan = off.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;

CREATE TABLE items (
	id int PRIMARY KEY,
	c01 int NOT NULL, c02 int NOT NULL, c03 int NOT NULL, c04 int NOT NULL,
	c05 int NOT NULL, c06 int NOT NULL, c07 int NOT NULL, c08 int NOT NULL,
	c09 int NOT NULL, c10 int NOT NULL, c11 int NOT NULL, c12 int NOT NULL,
	c13 int NOT NULL, c14 int NOT NULL, c15 int NOT NULL, c16 int NOT NULL,
	c17 int NOT NULL, c18 int NOT NULL, c19 int NOT NULL, c20 int NOT NULL,
	c21 int NOT NULL, c22 int NOT NULL, c23 int NOT NULL, c24 int NOT NULL,
	c25 int NOT NULL, c26 int NOT NULL, c27 int NOT NULL, c28 int NOT NULL,
	c29 int NOT NULL, c30 int NOT NULL, c31 int NOT NULL, c32 int NOT NULL,
	body text NOT NULL
);
INSERT INTO items
SELECT i,
	i % 100, (i + 1) % 101, (i + 2) % 102, (i + 3) % 103,
	(i + 4) % 104, (i + 5) % 105, (i + 6) % 106, (i + 7) % 107,
	(i + 8) % 108, (i + 9) % 109, (i + 10) % 110, (i + 11) % 111,
	(i + 12) % 112, (i + 13) % 113, (i + 14) % 114, (i + 15) % 115,
	(i + 16) % 116, (i + 17) % 117, (i + 18) % 118, (i + 19) % 119,
	(i + 20) % 120, (i + 21) % 121, (i + 22) % 122, (i + 23) % 123,
	(i + 24) % 124, (i + 25) % 125, (i + 26) % 126, (i + 27) % 127,
	(i + 28) % 128, (i + 29) % 129, (i + 30) % 130, (i + 31) % 131,
	concat_ws(' ', CASE WHEN i % 3 = 0 THEN 'rareterm' END, 'common', 'tok' || (i % 11))
FROM generate_series(1, 6000) i;
CREATE INDEX items_text ON items USING sift (body);
CREATE INDEX items_col ON items USING sift_col (
	c01, c02, c03, c04, c05, c06, c07, c08, c09, c10, c11, c12, c13, c14, c15, c16,
	c17, c18, c19, c20, c21, c22, c23, c24, c25, c26, c27, c28, c29, c30, c31, c32
);
VACUUM (FREEZE, ANALYZE) items;

CREATE TABLE t_items (LIKE items) USING sift_table;
INSERT INTO t_items SELECT * FROM items;
CREATE INDEX t_items_text ON t_items USING sift (body);
VACUUM (FREEZE, ANALYZE) t_items;
RESET client_min_messages;

SET effective_cache_size = '8kB';

CREATE FUNCTION chunk_mem() RETURNS bigint LANGUAGE sql VOLATILE AS
$$SELECT coalesce(sum(total_bytes), 0)::bigint FROM pg_backend_memory_contexts WHERE name = 'sift hybrid chunk'$$;

CREATE FUNCTION hy_strategy(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; n text := 'none'; s text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Hybrid ' THEN n := substring(l from 'Custom Scan \((Sift Hybrid (?:Scan|Aggregate))\)'); END IF;
		IF l ~ 'Search Strategy: ' THEN s := substring(l from 'Search Strategy: (.+)$'); END IF;
	END LOOP;
	RETURN trim(n || ' ' || s);
END $$;

CREATE FUNCTION hy_parity(q text, OUT nrows bigint, OUT diff_agg_off bigint, OUT diff_scan_off bigint) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE 'CREATE TEMP TABLE r_cur AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE r_agg_off AS ' || q;
	RESET sift.enable_agg;
	PERFORM set_config('sift.enable_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE r_scan_off AS ' || q;
	RESET sift.enable_scan;
	SELECT count(*) INTO nrows FROM r_cur;
	SELECT count(*) INTO diff_agg_off FROM ((TABLE r_cur EXCEPT ALL TABLE r_agg_off) UNION ALL (TABLE r_agg_off EXCEPT ALL TABLE r_cur)) d;
	SELECT count(*) INTO diff_scan_off FROM ((TABLE r_cur EXCEPT ALL TABLE r_scan_off) UNION ALL (TABLE r_scan_off EXCEPT ALL TABLE r_cur)) d;
	DROP TABLE r_cur, r_agg_off, r_scan_off;
END $$;

SET work_mem = '512kB';
SELECT hy_strategy(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM items WHERE body @@> ''rareterm'' AND c01 < 90'
) AS strategy_512kb;

SELECT count(*),
	sum(c01+c02+c03+c04+c05+c06+c07+c08+c09+c10+c11+c12+c13+c14+c15+c16+
		c17+c18+c19+c20+c21+c22+c23+c24+c25+c26+c27+c28+c29+c30+c31+c32) AS checksum,
	max(cm) <= 512 * 1024 / 2 AS within_half_work_mem_512kb
FROM (
	SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,
		c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32,
		chunk_mem() AS cm
	FROM items WHERE body @@> 'rareterm' AND c01 < 90
	OFFSET 0
) s;

SELECT * FROM hy_parity(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM items WHERE body @@> ''rareterm'' AND c01 < 90'
);

SET work_mem = '1MB';
SELECT count(*),
	sum(c01+c02+c03+c04+c05+c06+c07+c08+c09+c10+c11+c12+c13+c14+c15+c16+
		c17+c18+c19+c20+c21+c22+c23+c24+c25+c26+c27+c28+c29+c30+c31+c32) AS checksum,
	max(cm) <= 1024 * 1024 / 2 AS within_half_work_mem_1mb
FROM (
	SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,
		c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32,
		chunk_mem() AS cm
	FROM items WHERE body @@> 'rareterm' AND c01 < 90
	OFFSET 0
) s;

SELECT * FROM hy_parity(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM items WHERE body @@> ''rareterm'' AND c01 < 90 ORDER BY sift.score(ctid) DESC'
);

SET work_mem = '2GB';
SELECT hy_strategy(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM items WHERE body @@> ''rareterm'' AND c01 < 90'
) AS strategy_2gb;

SELECT * FROM hy_parity(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM items WHERE body @@> ''rareterm'' AND c01 < 90'
);

-- wide 32-column sift_table parity vs sift.enable_agg = off and sift.enable_scan = off
SET work_mem = '512kB';
SELECT * FROM hy_parity(
	'SELECT c01,c02,c03,c04,c05,c06,c07,c08,c09,c10,c11,c12,c13,c14,c15,c16,' ||
	'c17,c18,c19,c20,c21,c22,c23,c24,c25,c26,c27,c28,c29,c30,c31,c32 ' ||
	'FROM t_items WHERE body @@> ''rareterm'' AND c01 < 90'
);

SELECT * FROM hy_parity(
	'SELECT c01, sum(c02 + c32), count(*) FROM t_items WHERE body @@> ''rareterm'' AND c01 < 90 GROUP BY c01'
);

RESET work_mem;
RESET effective_cache_size;

DROP FUNCTION chunk_mem(), hy_strategy(text), hy_parity(text);
DROP TABLE items, t_items;
DROP EXTENSION pg_sift;
