-- The join filter of a dimension (Sift Join Filter) prices the rows of the fact table it keeps. A condition of the dimension on its key is one on the key of the fact table, priced by
-- the statistics of that column. A condition on other columns of the dimension keeps some of its keys, and nothing tells which: when a few keys hold most rows of the fact table, the keys
-- it keeps may be those, and the filter keeps at least the rows the most common keys hold. 30 of 1000 dimension rows enabled, 10 of them coded hot: the skewed fact table names those 30
-- in 99 of 100 rows, the flat one names every key alike. The few one names 50 keys, 10 of them in 9 of 10 rows: a condition that keeps 60 dimension
-- rows (wide) keeps at least as many of its rows as one that keeps 30 (enabled). The filter is priced for the rows it keeps (none planned when it keeps most), and the rows are those of the normal plan.
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE dims (id int PRIMARY KEY, enabled bool NOT NULL, code text NOT NULL, wide bool NOT NULL);
INSERT INTO dims SELECT i, i <= 30, CASE WHEN i <= 10 THEN 'hot' ELSE 'c' || i % 70 END, i <= 60 FROM generate_series(1, 1000) i;
CREATE TABLE facts_skew (id int PRIMARY KEY, dim_id int NOT NULL, event_date int NOT NULL, val int NOT NULL);
INSERT INTO facts_skew SELECT i, CASE WHEN i % 100 = 0 THEN 31 + (i / 100) % 970 ELSE 1 + i % 30 END, i / 10, i % 1000 FROM generate_series(1, 50000) i;
CREATE TABLE facts_flat (id int PRIMARY KEY, dim_id int NOT NULL, event_date int NOT NULL, val int NOT NULL);
INSERT INTO facts_flat SELECT i, 1 + (i * 7919) % 1000, i / 10, i % 1000 FROM generate_series(1, 50000) i;
CREATE TABLE facts_few (id int PRIMARY KEY, dim_id int NOT NULL, event_date int NOT NULL, val int NOT NULL);
INSERT INTO facts_few SELECT i, CASE WHEN i % 10 = 0 THEN 11 + (i / 10) % 40 ELSE 1 + i % 10 END, i / 10, i % 1000 FROM generate_series(1, 50000) i;
CREATE INDEX facts_skew_date ON facts_skew (event_date);
CREATE INDEX facts_flat_date ON facts_flat (event_date);
CREATE INDEX facts_few_date ON facts_few (event_date);
CREATE INDEX facts_skew_col ON facts_skew USING sift_col (id, dim_id, event_date, val);
CREATE INDEX facts_flat_col ON facts_flat USING sift_col (id, dim_id, event_date, val);
CREATE INDEX facts_few_col ON facts_few USING sift_col (id, dim_id, event_date, val);
VACUUM (FREEZE, ANALYZE) dims, facts_skew, facts_flat, facts_few;
RESET client_min_messages;

-- the share of the fact table the join filter keeps (NULL without one), with the other scans of the fact table off, and whether its price is for no less than half and no more than
-- twice that share
CREATE FUNCTION sip_share(q text, OUT kept numeric, OUT priced_near bool) LANGUAGE plpgsql AS $$
DECLARE j jsonb; node jsonb;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	SELECT p INTO node FROM jsonb_path_query(j, 'strict $.**') p WHERE jsonb_typeof(p) = 'object' AND p ->> 'Custom Plan Provider' = 'Sift Join Filter' LIMIT 1;
	kept := round((node ->> 'Actual Rows')::numeric / 50000, 2);
	priced_near := CASE WHEN node IS NOT NULL THEN abs(ln(greatest((node ->> 'Plan Rows')::numeric, 250) / greatest((node ->> 'Actual Rows')::numeric, 250))) <= ln(2) END;
END $$;

-- whether the plan of the statement has the join filter, and whether its rows are those of the normal plan
CREATE FUNCTION sip_plan(q text, OUT sip bool, OUT same bool) LANGUAGE plpgsql AS $$
DECLARE pl text; a text; b text;
BEGIN
	sip := false;
	FOR pl IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP
		sip := sip OR pl ~ 'Sift Join Filter';
	END LOOP;
	EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO b;
	same := a IS NOT DISTINCT FROM b;
END $$;

CREATE TABLE shapes (n serial, fact text, cond text);
INSERT INTO shapes (fact, cond) VALUES
	('facts_skew', 'd.enabled'),
	('facts_skew', 'd.code = ''hot'''),
	('facts_skew', 'd.code IN (''c1'', ''c2'', ''c3'')'),
	('facts_skew', 'd.id BETWEEN 500 AND 520'),
	('facts_skew', 'd.id <= 30'),
	('facts_flat', 'd.enabled'),
	('facts_flat', 'd.code = ''hot'''),
	('facts_flat', 'd.id BETWEEN 500 AND 520'),
	('facts_few', 'd.enabled'),
	('facts_few', 'd.wide');

SELECT n, fact, cond, s.*
FROM shapes, sip_share(format('SELECT f.id, f.val FROM %s f JOIN dims d ON d.id = f.dim_id WHERE %s', fact, cond)) s ORDER BY n;

-- the plans PostgreSQL makes with them, alone and with a narrow range of the fact table its index reads
SELECT n, fact, cond, p.*, r.*
FROM shapes, sip_plan(format('SELECT f.id, f.val FROM %s f JOIN dims d ON d.id = f.dim_id WHERE %s', fact, cond)) p,
	sip_plan(format('SELECT f.id, f.val FROM %s f JOIN dims d ON d.id = f.dim_id WHERE %s AND f.event_date >= 4950', fact, cond)) r ORDER BY n;

DROP FUNCTION sip_share(text), sip_plan(text);
DROP TABLE shapes, facts_skew, facts_flat, facts_few, dims;
