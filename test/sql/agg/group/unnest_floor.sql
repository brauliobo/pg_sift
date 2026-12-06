-- The groups the planner expects of an unnest over a lookup it has no statistics for (a CTE of keys whose conditions PostgreSQL takes as keeping one row): PostgreSQL's rows are
-- the floor it gives the lookup (one) times the 100 of the function, a handful of rows where the elements of the table's rows are many and the groups
-- are as many as the distinct values of the key. The scan reports the groups of the distinct values the index holds for the key, no more than the
-- elements: within a factor of two of the groups it returns, where PostgreSQL's rows are a tenth of them.
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE ug_rows (id int PRIMARY KEY, prop_id int NOT NULL, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO ug_rows SELECT i, 1 + i % 40,
	jsonb_build_array(jsonb_build_object('name', 'n' || (hashint4(i) & 8191)), jsonb_build_object('name', 'n' || (hashint4(i + 7) & 8191)),
					  jsonb_build_object('name', 'n' || (hashint4(i + 13) & 8191)))
	FROM generate_series(1, 60000) i;
SET client_min_messages = warning;
CREATE INDEX ug_rows_col ON ug_rows USING sift_col (id, prop_id, items);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) ug_rows;
-- a lookup whose rows PostgreSQL takes as one, whatever it returns (three conditions it prices at 0.005 each keep the ids of every row: the join keeps them all)
CREATE TABLE ug_keys AS SELECT id, prop_id FROM ug_rows;
ANALYZE ug_keys;

CREATE FUNCTION est_rows(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN RETURN substring(l FROM 'rows=(\d+)')::bigint; END IF;
	END LOOP;
	RETURN NULL;
END $$;

CREATE FUNCTION groups_of(q text) RETURNS TABLE (planned_rows_ok bool, groups bigint) LANGUAGE plpgsql AS $$
DECLARE e bigint;
BEGIN
	e := est_rows(q);
	EXECUTE format('SELECT count(*) FROM (%s) x', q) INTO groups;
	planned_rows_ok := e IS NOT NULL AND e BETWEEN groups / 2.0 AND groups * 2.0;
	RETURN NEXT;
END $$;

SELECT planned_rows_ok, groups > 5000 AS many FROM groups_of($q$
WITH ids AS MATERIALIZED (SELECT id FROM ug_keys WHERE id % 60001 = id AND prop_id % 41 = prop_id AND id % 60002 = id)
SELECT e->>'name' AS name, count(*) AS n FROM ug_rows r JOIN ids ON ids.id = r.id, jsonb_array_elements(r.items) e GROUP BY 1
$q$);

DROP FUNCTION groups_of(text), est_rows(text);
DROP TABLE ug_rows, ug_keys;
