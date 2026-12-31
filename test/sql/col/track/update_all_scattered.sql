-- Updates of all rows of a table whose index keeps neighbouring rows in different granules. Each update looks its row up in the column delta chain of the index. A page of that
-- chain is decoded once, not once for each row, so the decoded records for each lookup do not grow with the table, and the answers match a table without sift.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION lookup_work() RETURNS int8[] LANGUAGE sql AS $$
	SELECT ARRAY[max(backend_visits) FILTER (WHERE resource_id = 'col_delta_point.visits'), max(backend_visits) FILTER (WHERE resource_id = 'visit_page.records')]
	FROM sift._test_phases() WHERE phase_id = 'table.delta.lookup' $$;
CREATE TEMP TABLE passes (nrows int, pass int, lookups int8, records int8);
CREATE FUNCTION update_all(nrows int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE a int8[]; b int8[];
BEGIN
	EXECUTE format('CREATE TABLE facts_%s (id int, tenant_id int, amount numeric, body text) WITH (autovacuum_enabled = false)', nrows);
	EXECUTE format('INSERT INTO facts_%s SELECT i, i %% 100, i %% 997, ''text value '' || i FROM generate_series(1, %s) i', nrows, nrows);
	EXECUTE format('CREATE INDEX ON facts_%s USING sift_col (tenant_id, amount, body)', nrows);
	FOR pass IN 1..2 LOOP
		a := lookup_work();
		EXECUTE format('UPDATE facts_%s SET amount = amount + 1', nrows);
		b := lookup_work();
		INSERT INTO passes VALUES (nrows, pass, b[1] - a[1], b[2] - a[2]);
	END LOOP;
END $$;
SELECT update_all(4000);
SELECT update_all(16000);

SELECT nrows, pass, lookups > 0 AS looked_up, records <= 8 * lookups AS few_records_per_lookup FROM passes ORDER BY 1, 2;

SET sift.enable_agg = on;
CREATE TEMP TABLE with_sift AS SELECT tenant_id, count(*) AS n, sum(amount) AS s, min(body) AS b FROM facts_16000 GROUP BY 1;
SET sift.enable_agg = off;
CREATE TEMP TABLE without_sift AS SELECT tenant_id, count(*) AS n, sum(amount) AS s, min(body) AS b FROM facts_16000 GROUP BY 1;
SELECT count(*) AS different FROM (TABLE with_sift EXCEPT TABLE without_sift) d;
SELECT count(*) AS n, sum(s) = (SELECT sum(i % 997 + 2) FROM generate_series(1, 16000) i) AS updated_twice FROM without_sift;

DROP FUNCTION update_all(int);
DROP FUNCTION lookup_work();
DROP TABLE facts_4000, facts_16000;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
