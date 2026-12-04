-- The price of a Sift path moves the way the planner settings say it should: a cold cache (a small effective_cache_size) and a slow disk (random_page_cost 4 against 1.1
-- of an NVMe drive) never make a path cheaper, a dearer page never makes a cold scan cheaper, more hash memory (work_mem,
-- hash_mem_multiplier) never makes the groups dearer, and a qual PostgreSQL evaluates (a cast of a JSON member) adds to the scan of a sift_table. The rows stay those of the normal plan.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE mo_facts (id int NOT NULL, kind int NOT NULL, a int NOT NULL, b int NOT NULL, amount numeric(10,2) NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO mo_facts SELECT i, i % 7, i % 100, 99 - i % 100, (i % 1000) / 10.0, 'label_' || (i % 5000) || repeat('x', 40) FROM generate_series(1, 50000) i;
CREATE INDEX mo_facts_col ON mo_facts USING sift_col (id, kind, a, b, amount, label);
-- a Format 2 sift_table: the scan of a Format 1 one leaves no qual of a JSON member to PostgreSQL, it refuses the statement
BEGIN;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', true); END IF; END $$;
CREATE TABLE mo_tbl (id int NOT NULL, kind int NOT NULL, label text NOT NULL, doc jsonb NOT NULL) USING sift_table;
INSERT INTO mo_tbl SELECT i, i % 7, 'label_' || (i % 5000) || repeat('x', 40), jsonb_build_object('n', i % 10) FROM generate_series(1, 50000) i;
COMMIT;
VACUUM (FREEZE, ANALYZE) mo_facts, mo_tbl;

-- the price of the aggregate scan of q under the settings of the transaction, as sift.explain_why reports it
CREATE FUNCTION scan_cost(q text) RETURNS float8 LANGUAGE sql AS $$ SELECT scan_cost FROM sift.explain_why(q) WHERE arm = 'single' $$;
-- the same with the setting s at v, then s back at its value before, so that no call prices under the setting of another
CREATE FUNCTION cost_at(q text, s text, v text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE was text := current_setting(s); c float8;
BEGIN
	PERFORM set_config(s, v, true);
	c := scan_cost(q);
	PERFORM set_config(s, was, true);
	RETURN c;
END $$;

CREATE TABLE mo_queries (name text, q text);
INSERT INTO mo_queries VALUES
	('grouped', 'SELECT kind, count(*), sum(amount) FROM mo_facts GROUP BY kind'),
	('filtered', 'SELECT kind, count(*) FROM mo_facts WHERE a < 10 GROUP BY kind'),
	('many groups', 'SELECT id % 20000, count(*) FROM mo_facts GROUP BY 1'),
	('table', 'SELECT kind, count(*) FROM mo_tbl GROUP BY kind');

-- C-01. A small cache: a dearer page never makes a cheaper scan
BEGIN;
SET LOCAL effective_cache_size = '8kB';
SELECT name, cost_at(q, 'seq_page_cost', '2') >= cost_at(q, 'seq_page_cost', '1') AS dearer_pages_not_cheaper FROM mo_queries ORDER BY name;
COMMIT;

-- C-02. A cold cache and a slow disk never make a path cheaper than a warm cache and an NVMe drive
BEGIN;
SELECT name, cost_at(q, 'effective_cache_size', '16MB') >= cost_at(q, 'effective_cache_size', '4GB') AS cold_not_cheaper,
	cost_at(q, 'random_page_cost', '4') >= cost_at(q, 'random_page_cost', '1.1') AS slow_disk_not_cheaper FROM mo_queries ORDER BY name;
COMMIT;

-- C-03. More hash memory never makes the groups dearer
BEGIN;
SET LOCAL work_mem = '64kB';
SELECT name, cost_at(q, 'hash_mem_multiplier', '1') >= cost_at(q, 'hash_mem_multiplier', '8') AS hash_mem_not_dearer FROM mo_queries ORDER BY name;
SELECT name, cost_at(q, 'work_mem', '64kB') >= cost_at(q, 'work_mem', '64MB') AS work_mem_not_dearer FROM mo_queries ORDER BY name;
COMMIT;

-- C-04. A cast of a JSON member PostgreSQL evaluates on every row of a sift_table adds to its scan, though every row passes it
SELECT scan_cost($q$SELECT kind, count(*) FROM mo_tbl WHERE (doc->>'n')::int >= 0 GROUP BY kind$q$) >
	scan_cost($q$SELECT kind, count(*) FROM mo_tbl GROUP BY kind$q$) AS json_cast_priced;

-- C-05. The rows of every query under the settings of an NVMe drive and of a cold cache are those of the normal plan
BEGIN;
SET LOCAL random_page_cost = 1.1;
SELECT name, sift_helpers.agg_check(q) AS differences FROM mo_queries ORDER BY name;
COMMIT;
BEGIN;
SET LOCAL effective_cache_size = '16MB';
SELECT name, sift_helpers.agg_check(q) AS differences FROM mo_queries ORDER BY name;
COMMIT;

DROP FUNCTION cost_at(text, text, text), scan_cost(text);
DROP TABLE mo_queries, mo_facts, mo_tbl;
DROP EXTENSION pg_sift_helpers;
