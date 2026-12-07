-- The quals of a Sift Aggregate whose operand a generic plan leaves a parameter: <> of an int4 column and an int8 parameter (a key of no operator class, the scan's own), of a text and
-- of a date column takes the value of each execution, and a NULL passes no row; a FILTER on a numeric expression the index stores, = ANY of a domain over an array or of a STABLE function (pruning
-- the partitions), a security barrier view over a partitioned table, and the price of every partition of one.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql

\ir test/common/sql/agg/same.sql

CREATE TABLE pq (id bigint, k int, d date, price numeric(10,2), qty int, t text);
INSERT INTO pq SELECT i, i % 5, DATE '2025-01-01' + i % 5, (i % 50) + 0.5, 1 + i % 3, 'k' || i % 5 FROM generate_series(1, 5000) i;
CREATE INDEX pq_col ON pq USING sift_col (id, k, d, price, qty, t, ((price * qty)::numeric(12,2)));
VACUUM ANALYZE pq;

SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;
PREPARE ne8(bigint) AS SELECT k, count(*) FROM pq WHERE k <> $1 GROUP BY k ORDER BY k;
SELECT runs_in_scan('EXECUTE ne8(2)') AS scan;
EXECUTE ne8(2);
EXECUTE ne8(4);
EXECUTE ne8(NULL);
PREPARE ne2(smallint) AS SELECT count(*) FROM pq WHERE k <> $1;
EXECUTE ne2(0);
PREPARE net(text) AS SELECT t, count(*) FROM pq WHERE t <> $1 GROUP BY t ORDER BY t;
SELECT runs_in_scan('EXECUTE net(''k2'')') AS scan;
EXECUTE net('k2');
EXECUTE net(NULL);
PREPARE ned(date) AS SELECT d, count(*) FROM pq WHERE d <> $1 GROUP BY d ORDER BY d;
SELECT runs_in_scan('EXECUTE ned(''2025-01-03'')') AS scan;
EXECUTE ned('2025-01-03');
EXECUTE ned(NULL);
DEALLOCATE ALL;
RESET enable_seqscan;

-- the outer row's value of a LATERAL probe is a parameter of the scan too
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('lateral <>', $$SELECT o.x, s.n FROM (VALUES (1::bigint), (3::bigint), (NULL::bigint)) o(x) CROSS JOIN LATERAL (SELECT count(*) AS n FROM pq WHERE k <> o.x) s$$),
	('filter on a numeric expression', $$SELECT k, count(*) FILTER (WHERE (price * qty)::numeric(12,2) = 21.00) AS a, count(*) FILTER (WHERE (price * qty)::numeric(12,2) IN (21.00, 63.00)) AS b FROM pq GROUP BY k$$)
) v(name, q) ORDER BY 1;

-- = ANY of a parameter of a domain over an array prunes the partitions as of its base type
CREATE DOMAIN pq_ints AS int[];
CREATE TABLE pqp (id bigint, k int, v int) PARTITION BY LIST (k);
CREATE TABLE pqp0 PARTITION OF pqp FOR VALUES IN (0);
CREATE TABLE pqp1 PARTITION OF pqp FOR VALUES IN (1);
CREATE TABLE pqp2 PARTITION OF pqp FOR VALUES IN (2);
INSERT INTO pqp SELECT i, 1 + i % 2, i % 10 FROM generate_series(1, 30000) i;
CREATE INDEX pqp_col ON pqp USING sift_col (id, k, v);
VACUUM ANALYZE pqp;
SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;
CREATE FUNCTION pq_parts(stmt text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || stmt LOOP
		IF l ~ 'Partitions (Considered|Removed):' THEN r := r || btrim(l) || ' '; END IF;
	END LOOP;
	RETURN btrim(r);
END $$;
PREPARE pa(pq_ints) AS SELECT k, count(*) FROM pqp WHERE k = ANY ($1) GROUP BY k ORDER BY k;
SELECT runs_in_scan('EXECUTE pa(''{0,2}'')') AS scan, pq_parts('EXECUTE pa(''{0,2}'')') AS parts;
EXECUTE pa('{0,2}');
EXECUTE pa(NULL);
DEALLOCATE ALL;

-- a plain EXPLAIN of the generic plan never calls the STABLE function of = ANY that prunes the partitions at the start of an execution: only an execution does
CREATE FUNCTION pq_keys() RETURNS int[] LANGUAGE plpgsql STABLE AS $$
BEGIN
	IF current_setting('pq.raise', true) = 'on' THEN RAISE EXCEPTION 'pq_keys called'; END IF;
	RETURN '{2}';
END $$;
PREPARE pf AS SELECT k, count(*) FROM pqp WHERE k = ANY (pq_keys()) GROUP BY k ORDER BY k;
SELECT runs_in_scan('EXECUTE pf') AS scan, pq_parts('EXECUTE pf') AS parts;
EXECUTE pf;
SET pq.raise = on;
EXPLAIN (COSTS OFF) EXECUTE pf;
\set VERBOSITY terse
EXECUTE pf;
\set VERBOSITY default
RESET pq.raise;
DEALLOCATE ALL;
RESET plan_cache_mode;

-- a security barrier view over the partitioned table: its own quals pass first, a leaky function of the statement sees no row they hide
CREATE FUNCTION pq_leak(k int) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS $$ BEGIN IF k <> 1 THEN RAISE EXCEPTION 'leaked %', k; END IF; RETURN true; END $$;
CREATE VIEW pqp_one WITH (security_barrier) AS SELECT * FROM pqp WHERE k = 1;
SELECT v, count(*) FROM pqp_one WHERE pq_leak(k) GROUP BY v ORDER BY v LIMIT 2;

-- every partition of a list partitioned table prices the scan, not its first one of 30 rows beside two of 200,000: about the price of the same rows in one table, serial and parallel
CREATE TABLE pqc (id bigint, k int, v int) PARTITION BY LIST (k);
CREATE TABLE pqc0 PARTITION OF pqc FOR VALUES IN (0);
CREATE TABLE pqc1 PARTITION OF pqc FOR VALUES IN (1);
CREATE TABLE pqc2 PARTITION OF pqc FOR VALUES IN (2);
-- two partitions of 200,000 rows beside one of 30: pricing by the first partition alone would be off by four orders of magnitude
INSERT INTO pqc SELECT i, CASE WHEN i <= 30 THEN 0 ELSE 1 + i % 2 END, i % 10 FROM generate_series(1, 400000) i;
CREATE TABLE pqf AS TABLE pqc;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX pqc_col ON pqc USING sift_col (id, k, v);
CREATE INDEX pqf_col ON pqf USING sift_col (id, k, v);
RESET max_parallel_maintenance_workers;
VACUUM ANALYZE pqc, pqf;
CREATE FUNCTION pq_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	EXECUTE 'EXPLAIN ' || q INTO l;
	RETURN substring(l from 'cost=[0-9.]+\.\.([0-9.]+)')::float8;
END $$;
SELECT pq_cost('SELECT v, count(*), sum(id) FROM pqc GROUP BY v') / pq_cost('SELECT v, count(*), sum(id) FROM pqf GROUP BY v') BETWEEN 0.5 AND 2 AS serial_price;
SET max_parallel_workers_per_gather = 2; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0;
SELECT pq_cost('SELECT v, count(*), sum(id) FROM pqc GROUP BY v') / pq_cost('SELECT v, count(*), sum(id) FROM pqf GROUP BY v') BETWEEN 0.5 AND 2 AS parallel_price;
EXPLAIN (COSTS OFF) SELECT v, count(*), sum(id) FROM pqc GROUP BY v;
SELECT runq('SELECT v, count(*), sum(id) FROM pqc GROUP BY v', true) = runq('SELECT v, count(*), sum(id) FROM pqc GROUP BY v', false) AS same_rows;
SET max_parallel_workers_per_gather = 0; RESET parallel_setup_cost; RESET parallel_tuple_cost;
-- so do the row Top-N and a join of the partitions to a dimension: the price of the same rows in one table
CREATE TABLE pqd (id int PRIMARY KEY, label text);
INSERT INTO pqd SELECT i, 'd' || i % 3 FROM generate_series(0, 9) i;
ANALYZE pqd;
EXPLAIN (COSTS OFF) SELECT id, v FROM pqc WHERE v < 9 ORDER BY id DESC LIMIT 5;
SELECT pq_cost('SELECT id, v FROM pqc WHERE v < 9 ORDER BY id DESC LIMIT 5') / pq_cost('SELECT id, v FROM pqf WHERE v < 9 ORDER BY id DESC LIMIT 5') BETWEEN 0.5 AND 2 AS rows_price;
EXPLAIN (COSTS OFF) SELECT d.label, sum(f.id) FROM pqc f JOIN pqd d ON d.id = f.v WHERE d.label <> 'x' GROUP BY d.label;
SELECT pq_cost('SELECT d.label, sum(f.id) FROM pqc f JOIN pqd d ON d.id = f.v WHERE d.label <> ''x'' GROUP BY d.label') /
	pq_cost('SELECT d.label, sum(f.id) FROM pqf f JOIN pqd d ON d.id = f.v WHERE d.label <> ''x'' GROUP BY d.label') BETWEEN 0.5 AND 2 AS join_price;

DROP VIEW pqp_one;
DROP TABLE pq, pqp, pqc, pqf, pqd;
DROP DOMAIN pq_ints;
DROP FUNCTION pq_leak(int), pq_parts(text), pq_keys(), pq_cost(text), same(text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
