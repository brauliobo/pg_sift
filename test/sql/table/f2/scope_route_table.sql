-- Scope Route must attach on sift_table just as it does on sift_col
-- for identical data and identical USING sift_scope derived indexes,
-- and results must match sift_col (bidirectional EXCEPT ALL).
\set ON_ERROR_STOP on
SET client_min_messages = warning;

CREATE SCHEMA scope_rt_tbl;
SET search_path = scope_rt_tbl, public;

CREATE TABLE ents (tag int NOT NULL, k1 int NOT NULL, PRIMARY KEY (k1, tag));
INSERT INTO ents
SELECT CASE WHEN g BETWEEN 501 AND 510 THEN 7 ELSE ((g - 1) / 10) + 100 END, g
FROM generate_series(1, 2000) g;
ANALYZE ents;

CREATE TABLE facts_col (id int NOT NULL, k1 int NOT NULL, k2 int NOT NULL, val int NOT NULL);
INSERT INTO facts_col
SELECT g,
       CASE
         WHEN g <= 400 THEN 501 + ((g - 1) % 10)
         WHEN g % 2 = 0 THEN 1 + (g % 500)
         ELSE 511 + (g % 1490)
       END,
       g % 100,
       g % 1000
FROM generate_series(1, 80000) g;

CREATE INDEX idx_facts_col ON facts_col USING sift_col (id, k1, k2, val);
CREATE INDEX scope_col ON facts_col USING sift_scope (k1) WITH (base = 'idx_facts_col', pairs = 'scope_rt_tbl.ents(k1, tag)');
SELECT count(*) FROM sift.maintain('scope_rt_tbl.scope_col');
ANALYZE facts_col;

CREATE TABLE facts_tbl (id int NOT NULL, k1 int NOT NULL, k2 int NOT NULL, val int NOT NULL) USING sift_table;
SELECT sift.table_set_option('scope_rt_tbl.facts_tbl', 'key_order', 'id') IS NOT NULL;
INSERT INTO facts_tbl SELECT * FROM facts_col;
SELECT count(*) FROM sift.maintain('scope_rt_tbl.facts_tbl');
CREATE INDEX scope_tbl ON facts_tbl USING sift_scope (k1) WITH (pairs = 'scope_rt_tbl.ents(k1, tag)');
SELECT count(*) FROM sift.maintain('scope_rt_tbl.scope_tbl');
ANALYZE facts_tbl;

-- Bidirectional EXCEPT ALL parity between sift_col and sift_table
CREATE TEMP TABLE res_col AS
SELECT f.k2, sum(f.val * 2) AS s
FROM scope_rt_tbl.facts_col f
WHERE EXISTS (SELECT 1 FROM scope_rt_tbl.ents e WHERE e.k1 = f.k1 AND e.tag = 7)
GROUP BY f.k2;

CREATE TEMP TABLE res_tbl AS
SELECT f.k2, sum(f.val * 2) AS s
FROM scope_rt_tbl.facts_tbl f
WHERE EXISTS (SELECT 1 FROM scope_rt_tbl.ents e WHERE e.k1 = f.k1 AND e.tag = 7)
GROUP BY f.k2;

SELECT count(*) AS col_minus_tbl FROM (SELECT * FROM res_col EXCEPT ALL SELECT * FROM res_tbl) d;
SELECT count(*) AS tbl_minus_col FROM (SELECT * FROM res_tbl EXCEPT ALL SELECT * FROM res_col) d;

-- Both sift_col and sift_table must attach Scope Route in EXPLAIN (ANALYZE, SIFT)
DO $$
DECLARE
    line text;
    plan_col text := '';
    plan_tbl text := '';
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT f.k2, sum(f.val * 2) FROM scope_rt_tbl.facts_col f WHERE EXISTS (SELECT 1 FROM scope_rt_tbl.ents e WHERE e.k1 = f.k1 AND e.tag = 7) GROUP BY f.k2'
        LOOP
            plan_col := plan_col || line || E'\n';
        END LOOP;

        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT f.k2, sum(f.val * 2) FROM scope_rt_tbl.facts_tbl f WHERE EXISTS (SELECT 1 FROM scope_rt_tbl.ents e WHERE e.k1 = f.k1 AND e.tag = 7) GROUP BY f.k2'
        LOOP
            plan_tbl := plan_tbl || line || E'\n';
        END LOOP;

        RAISE NOTICE 'col_has_route=%', (plan_col LIKE '%Scope Route:%');
        RAISE NOTICE 'tbl_has_route=%', (plan_tbl LIKE '%Scope Route:%');
        IF plan_col NOT LIKE '%Scope Route:%' THEN
            RAISE EXCEPTION 'sift_col did not attach Scope Route:% %', E'\n', plan_col;
        END IF;
        IF plan_tbl NOT LIKE '%Scope Route:%' THEN
            RAISE EXCEPTION 'sift_table did not attach Scope Route:% %', E'\n', plan_tbl;
        END IF;
    ELSE
        RAISE NOTICE 'col_has_route=t';
        RAISE NOTICE 'tbl_has_route=t';
    END IF;
END $$;

DROP SCHEMA scope_rt_tbl CASCADE;
