-- While a query with a CTE over a table with a sift index is planned, sift answers PostgreSQL's requests for column statistics. The cost estimate of a BRIN index asks with a result
-- that PostgreSQL has not initialized: the answer must not depend on what was in it. A test build puts an invalid address there, so a read of it crashes.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
LOAD 'pg_sift';
CREATE SCHEMA cte_brin_cost;
SET search_path = cte_brin_cost, public;

CREATE TABLE facts (id int PRIMARY KEY, grp int NOT NULL, day date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 7, date '2025-01-01' + i / 50, i % 11 FROM generate_series(1, 20000) i;
CREATE INDEX facts_day_brin ON facts USING brin (day);
CREATE INDEX facts_grp_day_brin ON facts USING brin (grp, day);
CREATE INDEX facts_day_btree ON facts (day);
CREATE INDEX facts_columns ON facts USING sift_col (grp, day, amount);
CREATE TABLE parted (id int NOT NULL, day date NOT NULL, amount int NOT NULL) PARTITION BY RANGE (day);
CREATE TABLE parted_1 PARTITION OF parted FOR VALUES FROM ('2025-01-01') TO ('2025-07-01');
CREATE TABLE parted_2 PARTITION OF parted FOR VALUES FROM ('2025-07-01') TO ('2027-01-01');
INSERT INTO parted SELECT id, day, amount FROM facts;
CREATE INDEX ON parted USING brin (day);
CREATE INDEX ON parted (day);
CREATE INDEX ON parted USING sift_col (day, amount);
VACUUM (ANALYZE) facts, parted;

CREATE FUNCTION same_answer(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE ours text; native text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO ours;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO native;
	RETURN ours IS NOT NULL AND ours = native;
END $$;

SELECT name, same_answer(q) FROM (VALUES
	('one column', $$WITH c AS MATERIALIZED (SELECT grp, amount FROM facts WHERE day BETWEEN '2025-03-01' AND '2025-04-01') SELECT grp, sum(amount) FROM c GROUP BY 1$$),
	('two columns', $$WITH c AS (SELECT day, amount FROM facts WHERE grp = 3 AND day > '2025-11-01') SELECT count(*), sum(amount) FROM c$$),
	('read twice', $$WITH c AS (SELECT grp, day, amount FROM facts WHERE day < '2025-02-01') SELECT a.grp, count(*) FROM c a JOIN c b USING (grp, day) GROUP BY 1$$),
	('table read again', $$WITH c AS (SELECT grp, max(day) AS last FROM facts WHERE day < '2025-06-01' GROUP BY 1) SELECT f.grp, count(*) FROM facts f JOIN c ON f.grp = c.grp AND f.day = c.last GROUP BY 1$$),
	('partitions', $$WITH c AS (SELECT amount FROM parted WHERE day BETWEEN '2025-06-15' AND '2025-07-15') SELECT amount, count(*) FROM c GROUP BY 1$$)
) t (name, q);

-- the BRIN index is used, so its cost was estimated
SET enable_seqscan = off;
SET enable_indexscan = off;
SET sift.enable_agg = off;
DROP INDEX facts_day_btree;
EXPLAIN (COSTS OFF) WITH c AS MATERIALIZED (SELECT amount FROM facts WHERE day = '2025-03-01') SELECT count(*) FROM c;
DROP SCHEMA cte_brin_cost CASCADE;
