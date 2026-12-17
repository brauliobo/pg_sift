-- Ungrouped scalar aggregates with no matching input must emit one row (0, NULL, ...)
-- on every Sift execution path (scope summary, serial/parallel aggregate, preagg,
-- two-level join, and generic-plan prepared statements whose parameters prune every partition).
SET client_min_messages = warning;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;

CREATE FUNCTION esa_parity(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE esa_got AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE esa_want AS %s', q);
	SET LOCAL sift.enable_agg = on;
	EXECUTE '(SELECT count(*) FROM ((TABLE esa_got EXCEPT ALL TABLE esa_want) UNION ALL (TABLE esa_want EXCEPT ALL TABLE esa_got)) d)' INTO n;
	DROP TABLE esa_got, esa_want;
	RETURN n;
END $$;

CREATE FUNCTION esa_has_node(q text, pat text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ pat THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE TABLE esa_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO esa_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 20) m;

CREATE TABLE esa_dim (dim_id int PRIMARY KEY, tag text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO esa_dim SELECT d, 't' || d FROM generate_series(1, 5) d;

-- Partitioned facts with a scope summary on each partition (rows only on days 1..10 of Jan..Mar 2025)
CREATE TABLE esa_parts (id int NOT NULL, member_id int NOT NULL, dim_id int NOT NULL, at date NOT NULL, amount numeric(10,2) NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE esa_parts_1 PARTITION OF esa_parts FOR VALUES FROM ('2025-01-01') TO ('2025-02-01') WITH (autovacuum_enabled = false);
CREATE TABLE esa_parts_2 PARTITION OF esa_parts FOR VALUES FROM ('2025-02-01') TO ('2025-03-01') WITH (autovacuum_enabled = false);
CREATE TABLE esa_parts_3 PARTITION OF esa_parts FOR VALUES FROM ('2025-03-01') TO ('2025-04-01') WITH (autovacuum_enabled = false);
INSERT INTO esa_parts
SELECT g, 1 + g % 20, 1 + g % 5,
       (DATE '2025-01-01' + ((g % 3) * INTERVAL '1 month'))::date + (g % 10),
       (g % 50)::numeric(10,2)
FROM generate_series(1, 1500) g;
CREATE INDEX ON esa_parts_1 USING sift_col (id, member_id, dim_id, at, amount) WITH (scope = 'key_id: member_id -> esa_pairs(member_id, key_id)');
CREATE INDEX ON esa_parts_2 USING sift_col (id, member_id, dim_id, at, amount) WITH (scope = 'key_id: member_id -> esa_pairs(member_id, key_id)');
CREATE INDEX ON esa_parts_3 USING sift_col (id, member_id, dim_id, at, amount) WITH (scope = 'key_id: member_id -> esa_pairs(member_id, key_id)');
VACUUM ANALYZE esa_parts, esa_pairs, esa_dim;

-- 1. Generic-plan prepared statements over partitioned scope (all partitions pruned vs single empty subrange vs non-empty)
SET max_parallel_workers_per_gather = 0;
SET plan_cache_mode = force_generic_plan;

PREPARE esa_scope_total(date, date) AS
SELECT count(*), count(f.amount), sum(f.amount), avg(f.amount), min(f.amount), max(f.amount), count(DISTINCT f.member_id)
FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id
WHERE f.at >= $1 AND f.at < $2;

SELECT current_setting('sift.test_create_format1', true) = 'on'
    OR esa_has_node('EXECUTE esa_scope_total(''2030-01-01'', ''2030-02-01'')', 'Sift Scope Summary')
    AS scope_summary_chosen;

EXECUTE esa_scope_total('2030-01-01', '2030-02-01');
EXECUTE esa_scope_total('2025-02-20', '2025-02-25');
EXECUTE esa_scope_total('2025-02-01', '2025-03-01');

-- HAVING over pruned scalar aggregate
PREPARE esa_scope_having_pos(date, date) AS
SELECT count(*), sum(f.amount)
FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id
WHERE f.at >= $1 AND f.at < $2
HAVING count(*) > 0;

PREPARE esa_scope_having_zero(date, date) AS
SELECT count(*), sum(f.amount)
FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id
WHERE f.at >= $1 AND f.at < $2
HAVING count(*) = 0;

EXECUTE esa_scope_having_pos('2030-01-01', '2030-02-01');
EXECUTE esa_scope_having_zero('2030-01-01', '2030-02-01');

-- Grouped query over pruned partitions still emits 0 rows
PREPARE esa_scope_grouped(date, date) AS
SELECT p.key_id, count(*), sum(f.amount)
FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id
WHERE f.at >= $1 AND f.at < $2
GROUP BY 1 ORDER BY 1;

EXECUTE esa_scope_grouped('2030-01-01', '2030-02-01');

-- GROUPING SETS ((member_id), ()) over pruned partitions emits the grand-total row
PREPARE esa_scope_rollup(date, date) AS
SELECT f.member_id, count(*), sum(f.amount)
FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id
WHERE p.key_id = 1 AND f.at >= $1 AND f.at < $2
GROUP BY GROUPING SETS ((f.member_id), ());

EXECUTE esa_scope_rollup('2030-01-01', '2030-02-01');

-- Direct Sift Aggregate (no scope join) with generic-plan partition pruning, serial and parallel
PREPARE esa_direct_total(date, date) AS
SELECT count(*), sum(amount), min(amount), max(amount)
FROM esa_parts
WHERE at >= $1 AND at < $2;

EXECUTE esa_direct_total('2030-01-01', '2030-02-01');
SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
EXECUTE esa_direct_total('2030-01-01', '2030-02-01');

RESET plan_cache_mode;
RESET max_parallel_workers_per_gather;
RESET min_parallel_table_scan_size;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;

DEALLOCATE esa_scope_total;
DEALLOCATE esa_scope_having_pos;
DEALLOCATE esa_scope_having_zero;
DEALLOCATE esa_scope_grouped;
DEALLOCATE esa_scope_rollup;
DEALLOCATE esa_direct_total;

-- 2. Parity against stock PostgreSQL across unpartitioned and partitioned paths (serial & parallel)
CREATE TABLE esa_single (id int NOT NULL, member_id int NOT NULL, dim_id int NOT NULL, at date NOT NULL, amount numeric(10,2) NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO esa_single SELECT * FROM esa_parts;
CREATE INDEX ON esa_single USING sift_col (id, member_id, dim_id, at, amount) WITH (scope = 'key_id: member_id -> esa_pairs(member_id, key_id)');
VACUUM ANALYZE esa_single;

SET max_parallel_workers_per_gather = 0;
SELECT
	esa_parity('SELECT count(*), sum(f.amount) FROM esa_parts f JOIN esa_pairs p ON p.member_id = f.member_id WHERE f.at >= ''2030-01-01'' AND f.at < ''2030-02-01''') AS part_scope,
	esa_parity('SELECT count(*), sum(f.amount) FROM esa_single f JOIN esa_pairs p ON p.member_id = f.member_id WHERE f.at >= ''2030-01-01'' AND f.at < ''2030-02-01''') AS single_scope,
	esa_parity('SELECT count(*), sum(amount) FROM esa_single WHERE at >= ''2030-01-01'' AND at < ''2030-02-01''') AS single_direct,
	esa_parity('SELECT count(*), sum(f.amount) FROM esa_single f JOIN esa_dim d ON d.dim_id = f.dim_id WHERE f.at >= ''2030-01-01'' AND f.at < ''2030-02-01''') AS two_level;

SET max_parallel_workers_per_gather = 2;
SET min_parallel_table_scan_size = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SELECT
	esa_parity('SELECT count(*), sum(amount) FROM esa_single WHERE at >= ''2030-01-01'' AND at < ''2030-02-01''') AS par_direct,
	esa_parity('SELECT count(*), sum(f.amount) FROM esa_single f JOIN esa_dim d ON d.dim_id = f.dim_id WHERE f.at >= ''2030-01-01'' AND f.at < ''2030-02-01''') AS par_two_level;

DROP TABLE esa_single, esa_parts, esa_dim, esa_pairs;
DROP FUNCTION esa_parity(text), esa_has_node(text, text);
