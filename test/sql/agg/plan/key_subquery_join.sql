-- A GROUP BY key that is a scalar sub-select of one table tied to the query by equalities that hold a unique key of it, `(SELECT t.c FROM t WHERE t.id = e.k)`, is the column of the LEFT
-- JOIN of the query to the table on that key (src/agg/plan/flat_rewrite.c): the aggregate scan answers the join. A key the table does not have and a NULL key group as NULL, an output
-- expression of the column is NULL for them as the sub-select's is (the normal plan computes it above the join), and a key of two columns and a condition of the table's own hold. A sub-select whose ties hold no unique key keeps its
-- plan, and raises the same error when it finds two rows. pushed says the plan has a SiftAgg node, differences counts the rows that differ from the plan without the scan.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE tenants (id int PRIMARY KEY, kind text NOT NULL, region text);
INSERT INTO tenants SELECT g, (ARRAY['type_a', 'type_a', 'type_b', 'type_c'])[1 + g % 4], CASE WHEN g % 5 = 0 THEN NULL ELSE 'region' || (g % 3) END FROM generate_series(1, 40) g;
CREATE TABLE dim_a (set_id int, category_id int, label text NOT NULL, PRIMARY KEY (set_id, category_id));
INSERT INTO dim_a SELECT s, c, 'kind' || (s * 10 + c) % 7 FROM generate_series(1, 3) s, generate_series(1, 6) c;
CREATE TABLE dim_b (id int, label text NOT NULL);
INSERT INTO dim_b SELECT g, 'b' || g % 3 FROM generate_series(1, 45) g;
CREATE INDEX dim_b_id ON dim_b (id);
CREATE TABLE dim_c (id int, label text NOT NULL);
INSERT INTO dim_c SELECT g % 30, 'c' || g FROM generate_series(1, 60) g;
-- tenant ids 41 to 45 have no tenant, every 29th row has no tenant id
CREATE TABLE events (id bigint PRIMARY KEY, tenant_id int, set_id int, category_id int, status text, counter_a int, value_num numeric(12,2), flag_a bool);
INSERT INTO events SELECT g, CASE WHEN g % 29 = 0 THEN NULL ELSE 1 + (g * 7) % 45 END, 1 + g % 4, 1 + g % 6, (ARRAY['open', 'paid', 'void'])[1 + g % 3],
       CASE WHEN g % 17 = 0 THEN NULL ELSE (g * 11) % 51 END, ((g * 37) % 100000)::numeric / 100, g % 3 = 0
FROM generate_series(1, 3000) g;
CREATE INDEX events_col ON events USING sift_col (id, tenant_id, set_id, category_id, status, counter_a, value_num, flag_a);
VACUUM (FREEZE, ANALYZE) events, tenants, dim_a, dim_b, dim_c;

CREATE FUNCTION check_rows(q text) RETURNS TABLE (pushed bool, differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	SET LOCAL sift.agg_force = on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO differences FROM ((TABLE r_off EXCEPT ALL TABLE r_on) UNION ALL (TABLE r_on EXCEPT ALL TABLE r_off)) d;
	pushed := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
	DROP TABLE r_off, r_on;
	RETURN NEXT;
END $$;

-- the error of the statement with the scan off and on: NULL when it raises none
CREATE FUNCTION check_error(q text) RETURNS TABLE (off_state text, on_state text) LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.agg_force = on;
	BEGIN
		SET LOCAL sift.enable_agg = off;
		EXECUTE 'SELECT count(*) FROM (' || q || ') r';
	EXCEPTION WHEN OTHERS THEN off_state := SQLSTATE || ' ' || SQLERRM;
	END;
	BEGIN
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'SELECT count(*) FROM (' || q || ') r';
	EXCEPTION WHEN OTHERS THEN on_state := SQLSTATE || ' ' || SQLERRM;
	END;
	RETURN NEXT;
END $$;

CREATE TABLE cases (n serial, slug text, q text);
INSERT INTO cases (slug, q) VALUES
	('column_key', $q$SELECT (SELECT t.kind FROM tenants t WHERE t.id = e.tenant_id) AS ty, count(*) FROM events e GROUP BY 1$q$),
	('missing_and_null_keys', $q$SELECT (SELECT t.region FROM tenants t WHERE t.id = e.tenant_id) AS r, count(*) AS n, sum(counter_a) AS s FROM events e GROUP BY 1$q$),
	('output_expression', $q$SELECT (SELECT coalesce(t.region, 'none') FROM tenants t WHERE t.id = e.tenant_id) AS r, count(*) AS n FROM events e GROUP BY 1$q$),
	('two_keys', $q$SELECT status, (SELECT d.label FROM dim_a d WHERE d.set_id = e.set_id AND d.category_id = e.category_id) AS l, count(*) AS n FROM events e GROUP BY 1, 2$q$),
	('own_condition', $q$SELECT (SELECT t.kind FROM tenants t WHERE t.id = e.tenant_id AND t.region <> 'region1') AS ty, count(*) AS n FROM events e GROUP BY 1$q$),
	('where_having_filter', $q$SELECT (SELECT t.kind FROM tenants t WHERE t.id = e.tenant_id) AS ty, count(*) FILTER (WHERE flag_a) AS f, sum(value_num) AS v
		FROM events e WHERE status <> 'void' GROUP BY 1 HAVING count(*) > 100$q$),
	('order_limit', $q$SELECT (SELECT t.kind FROM tenants t WHERE t.id = e.tenant_id) AS ty, count(*) AS n FROM events e GROUP BY 1 ORDER BY 2 DESC LIMIT 2$q$),
	('not_unique_stays', $q$SELECT (SELECT b.label FROM dim_b b WHERE b.id = e.tenant_id) AS l, count(*) AS n FROM events e GROUP BY 1$q$);
ALTER TABLE tenants ADD COLUMN id64 bigint GENERATED ALWAYS AS (id::bigint) STORED;
CREATE UNIQUE INDEX ON tenants (id64);
INSERT INTO cases (slug, q) VALUES
    ('commuted_bigint_key', $q$SELECT (SELECT t.kind FROM tenants t WHERE e.tenant_id = t.id64) AS ty, count(*) FROM events e GROUP BY 1$q$),
    ('duplicate_filter_keys', $q$SELECT a.tenant_id, a.n, d.label FROM (SELECT tenant_id, count(*) AS n FROM events GROUP BY tenant_id) a
       JOIN dim_c d ON d.id = a.tenant_id WHERE d.label IS NOT NULL$q$);
SELECT slug, (check_rows(q)).* FROM cases ORDER BY n;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT slug, (check_rows(q)).* FROM cases WHERE slug IN ('column_key', 'missing_and_null_keys', 'two_keys') ORDER BY n;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
-- ties that hold no unique key: two rows of dim_c for an id raise the error of the sub-select either way
SELECT * FROM check_error($q$SELECT (SELECT c.label FROM dim_c c WHERE c.id = e.tenant_id) AS l, count(*) AS n FROM events e GROUP BY 1$q$);
-- the plan: the scan joins the tenants
SET sift.agg_force = on;
EXPLAIN (COSTS OFF) SELECT (SELECT t.kind FROM tenants t WHERE t.id = e.tenant_id) AS ty, count(*) FROM events e GROUP BY 1;
RESET sift.agg_force;
DROP FUNCTION check_rows(text);
DROP FUNCTION check_error(text);
DROP TABLE cases, events, tenants, dim_a, dim_b, dim_c;
DROP EXTENSION pg_sift;
