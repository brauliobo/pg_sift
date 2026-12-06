-- A join condition that may raise and compares a key of an index of the dimension: PostgreSQL may test it in the Index Cond of a parameterized scan of the dimension, for every fact
-- row before the other conditions and whether or not a dimension row matches, so the scan, which tests it on the pairs only, is not planned. Each statement is compared with the normal
-- plan (sift.enable_agg = off), errors included: a row comparison, an arm of an OR (a BitmapOr of index scans), and an index of a partition or of an inheritance child only.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, '' | '' ORDER BY r::text) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error: ' || SQLERRM;
END $$;

CREATE FUNCTION node_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift' THEN RETURN substring(l from 'Custom Scan \((Sift [A-Za-z -]+)\)'); END IF;
	END LOOP;
	RETURN 'none';
END $$;

-- the node, whether the normal plan gives the same answer, and the answer
CREATE FUNCTION check_q(q text, OUT node text, OUT same bool, OUT got text) LANGUAGE plpgsql AS $$
DECLARE want text;
BEGIN
	node := node_of(q);
	got := answer(q);
	SET LOCAL sift.enable_agg = off;
	want := answer(q);
	SET LOCAL sift.enable_agg = on;
	same := got IS NOT DISTINCT FROM want;
END $$;

-- fact row 900 divides by zero, has no dimension row (dim_id 99999) and a kind no dimension row passes (d.kind > 'z'): only a condition tested for every fact row raises
CREATE TABLE rf (id int PRIMARY KEY, dim_id int NOT NULL, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rf SELECT i, CASE WHEN i = 900 THEN 99999 ELSE 1 + i % 50 END, CASE WHEN i = 900 THEN 'z' ELSE 'k' || i % 5 END FROM generate_series(1, 3000) i;
CREATE INDEX rf_col ON rf USING sift_col (id, dim_id, kind);
CREATE TABLE rd (id int NOT NULL, score numeric NOT NULL, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rd SELECT i, i % 7, 'k' || i % 3 FROM generate_series(1, 50) i;
CREATE INDEX rd_id_score ON rd (id, score);
CREATE TABLE ro (id int NOT NULL, score numeric NOT NULL, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ro SELECT * FROM rd;
CREATE INDEX ro_id ON ro (id);
CREATE INDEX ro_score ON ro (score);
CREATE TABLE rh (id int NOT NULL, score numeric NOT NULL, kind text NOT NULL) PARTITION BY HASH (id);
CREATE TABLE rh_0 PARTITION OF rh FOR VALUES WITH (MODULUS 2, REMAINDER 0) WITH (autovacuum_enabled = false);
CREATE TABLE rh_1 PARTITION OF rh FOR VALUES WITH (MODULUS 2, REMAINDER 1) WITH (autovacuum_enabled = false);
INSERT INTO rh SELECT * FROM rd;
CREATE INDEX rh_0_id_score ON rh_0 (id, score);
CREATE INDEX rh_1_id_score ON rh_1 (id, score);
CREATE TABLE ri (id int NOT NULL, score numeric NOT NULL, kind text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE ri_c () INHERITS (ri) WITH (autovacuum_enabled = false);
INSERT INTO ri_c SELECT * FROM rd;
CREATE INDEX ri_c_id_score ON ri_c (id, score);
VACUUM ANALYZE rf;
ANALYZE rd, ro, rh, ri, ri_c;
SET enable_hashjoin = off;
SET enable_mergejoin = off;

SELECT q, (check_q(q)).* FROM (VALUES
	-- a row comparison of the keys of rd_id_score
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND (d.id, d.score) < (f.dim_id, 100.0 / (f.id - 900)) GROUP BY f.kind$$),
	-- the key of the indexes of the partitions of rh, which has none
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rh d ON d.id = f.dim_id AND d.score < 100.0 / (f.id - 900) GROUP BY f.kind$$),
	-- the key of the index of the inheritance child of ri, which has none
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN ri d ON d.id = f.dim_id AND d.score < 100.0 / (f.id - 900) GROUP BY f.kind$$),
	-- a column of no index: the scan tests it on the pairs, as PostgreSQL does
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND d.kind < (100.0 / (f.id - 900))::text GROUP BY f.kind$$)
) v(q);

-- an arm of an OR on the key of ro_score, beside one on the key of ro_id: the BitmapOr of PostgreSQL's plan without a sequential scan
SET enable_seqscan = off;
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT f.kind, count(*) FROM rf f JOIN ro d ON (d.score = 100.0 / (f.id - 900) OR d.id = f.dim_id) AND d.kind > f.kind GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN ro d ON (d.score = 100.0 / (f.id - 900) OR d.id = f.dim_id) AND d.kind > f.kind GROUP BY f.kind$$)
) v(q);
RESET enable_seqscan;

RESET enable_hashjoin;
RESET enable_mergejoin;
DROP TABLE rf, rd, ro, rh, ri_c, ri;
DROP FUNCTION check_q(text), node_of(text), answer(text);
