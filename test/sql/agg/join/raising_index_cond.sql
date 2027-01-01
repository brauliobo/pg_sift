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
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND d.kind < (100.0 / (f.id - 900))::text GROUP BY f.kind$$),
	-- other legal node kinds on the join: a scalar array, a null test, a boolean expression, a CASE and a relabel
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND d.kind = ANY (ARRAY['k0', 'k1']) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND d.kind IS NOT NULL GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND (d.score > 1 OR d.score < 0) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND CASE WHEN d.score > 1 THEN true ELSE false END GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rd d ON d.id = f.dim_id AND d.kind::text < 'z' GROUP BY f.kind$$)
) v(q);

-- an arm of an OR on the key of ro_score, beside one on the key of ro_id: the BitmapOr of PostgreSQL's plan without a sequential scan
SET enable_seqscan = off;
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT f.kind, count(*) FROM rf f JOIN ro d ON (d.score = 100.0 / (f.id - 900) OR d.id = f.dim_id) AND d.kind > f.kind GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN ro d ON (d.score = 100.0 / (f.id - 900) OR d.id = f.dim_id) AND d.kind > f.kind GROUP BY f.kind$$)
) v(q);
RESET enable_seqscan;

-- a key of an index of the fact table (rs_dim_score, the ones of its partitions in rsp): PostgreSQL may parameterize the scan of the fact by the dimension on the outer side of an inner or
-- a right join, and test it for every dimension row (dimension row 900 divides by zero and matches no fact row)
CREATE TABLE rs (id int NOT NULL, dim_id int NOT NULL, kind text NOT NULL, score numeric NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rs SELECT id, dim_id, kind, id % 7 FROM rf;
CREATE INDEX rs_col ON rs USING sift_col (id, dim_id, kind, score);
CREATE INDEX rs_dim_score ON rs (dim_id, score);
CREATE TABLE rsp (id int NOT NULL, dim_id int NOT NULL, kind text NOT NULL, score numeric NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE rsp_0 PARTITION OF rsp FOR VALUES FROM (MINVALUE) TO (1500) WITH (autovacuum_enabled = false);
CREATE TABLE rsp_1 PARTITION OF rsp FOR VALUES FROM (1500) TO (MAXVALUE) WITH (autovacuum_enabled = false);
INSERT INTO rsp SELECT * FROM rs;
CREATE INDEX rsp_col ON rsp USING sift_col (id, dim_id, kind, score);
CREATE INDEX rsp_dim_score ON rsp (dim_id, score);
CREATE TABLE rz (id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rz SELECT i FROM generate_series(1, 50) i UNION ALL SELECT 900;
-- an index of binary-coercible cast expressions: on varchar of a text column (rx, and the partitions of rxp) and on text of a varchar one (rv)
CREATE TABLE rx (id int NOT NULL, kind varchar(20) NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rx SELECT id, kind FROM rd;
CREATE INDEX rx_id_kind ON rx (id, (kind::text));
CREATE TABLE rxp (id int NOT NULL, kind varchar(20) NOT NULL) PARTITION BY HASH (id);
CREATE TABLE rxp_0 PARTITION OF rxp FOR VALUES WITH (MODULUS 2, REMAINDER 0) WITH (autovacuum_enabled = false);
CREATE TABLE rxp_1 PARTITION OF rxp FOR VALUES WITH (MODULUS 2, REMAINDER 1) WITH (autovacuum_enabled = false);
INSERT INTO rxp SELECT id, kind FROM rd;
CREATE INDEX rxp_0_id_kind ON rxp_0 (id, (kind::text));
CREATE INDEX rxp_1_id_kind ON rxp_1 (id, (kind::text));
CREATE TABLE rv (id int NOT NULL, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO rv SELECT id, upper(kind) FROM rd;
CREATE INDEX rv_id_kind ON rv (id, (lower(kind)::varchar));
-- arms of a UNION ALL that cast varchar to text, over tables with a plain index
CREATE TABLE ru1 (id int NOT NULL, kind varchar(20) NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE ru2 (id int NOT NULL, kind varchar(20) NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ru1 SELECT id, kind FROM rd WHERE id <= 25;
INSERT INTO ru2 SELECT id, kind FROM rd WHERE id > 25;
CREATE INDEX ru1_id_kind ON ru1 (id, kind);
CREATE INDEX ru2_id_kind ON ru2 (id, kind);
VACUUM ANALYZE rs, rsp, rz, rx, rxp, rv, ru1, ru2;

SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT f.kind, count(*) FROM rs f JOIN rz d ON f.dim_id = d.id AND f.score < 100.0 / (d.id - 900) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*) FROM rs f RIGHT JOIN rz d ON f.dim_id = d.id AND f.score < 100.0 / (d.id - 900) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*) FROM rsp f JOIN rz d ON f.dim_id = d.id AND f.score < 100.0 / (d.id - 900) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*) FROM rsp f RIGHT JOIN rz d ON f.dim_id = d.id AND f.score < 100.0 / (d.id - 900) GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rx d ON d.id = f.dim_id AND d.kind::text < (100.0 / (f.id - 900))::text GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rxp d ON d.id = f.dim_id AND d.kind::text < (100.0 / (f.id - 900))::text GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rv d ON d.id = f.dim_id AND lower(d.kind)::varchar < (100.0 / (f.id - 900))::text
		GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN (SELECT id, kind::text AS kind FROM ru1 UNION ALL SELECT id, kind::text AS kind FROM ru2) d
		ON d.id = f.dim_id AND d.kind < (100.0 / (f.id - 900))::text GROUP BY f.kind$$),
	-- a WHERE condition on a column of a UNION ALL that the LEFT JOIN nulls is tested above the join, never in an Index Cond of an arm: a cast column, the whole row, and one that raises
	($$SELECT f.kind, count(*) FROM rf f LEFT JOIN (SELECT id, kind::text AS kind FROM ru1 UNION ALL SELECT id, kind::text AS kind FROM ru2) d ON d.id = f.dim_id
		WHERE d.kind IS NULL OR d.kind < f.kind GROUP BY f.kind$$),
	($$SELECT f.kind, count(*) FROM rf f LEFT JOIN (SELECT id, kind FROM ru1 UNION ALL SELECT id, kind FROM ru2) d ON d.id = f.dim_id
		WHERE d IS NULL OR d::text < f.kind GROUP BY f.kind$$),
	($$SELECT f.kind, count(*) FROM rf f LEFT JOIN (SELECT id, kind::text AS kind FROM ru1 UNION ALL SELECT id, kind::text AS kind FROM ru2) d ON d.id = f.dim_id
		WHERE d.kind IS NULL OR d.kind < (100.0 / (f.id - 900))::text GROUP BY f.kind$$),
	-- conditions that cannot raise are still the node's
	($$SELECT f.kind, count(*) FROM rs f JOIN rz d ON f.dim_id = d.id AND f.score < 100.0 + d.id GROUP BY f.kind$$),
	($$SELECT f.kind, count(*), count(d.id) FROM rf f LEFT JOIN rx d ON d.id = f.dim_id AND d.kind::text < f.kind GROUP BY f.kind$$)
) v(q);

RESET enable_hashjoin;
RESET enable_mergejoin;
DROP TABLE rf, rd, ro, rh, ri_c, ri, rs, rsp, rz, rx, rxp, rv, ru1, ru2;
DROP FUNCTION check_q(text), node_of(text), answer(text);
