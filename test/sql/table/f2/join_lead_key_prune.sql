-- Unified lead-key join pruning for sift_table and sift_col.
-- When a sift_table has key_order = 'k1' and is joined on k1 against a selective
-- dimension table, it must price lead-key pruning and choose Sift Aggregate just
-- like sift_col (k1, k2, val), matching plain PostgreSQL output (EXCEPT ALL).
SET client_min_messages = warning;

DROP SCHEMA IF EXISTS tbl_lead_key_prune CASCADE;
CREATE SCHEMA tbl_lead_key_prune;
SET search_path = tbl_lead_key_prune, public;

CREATE TABLE dims (k1 int PRIMARY KEY, tag int NOT NULL);
INSERT INTO dims SELECT g, g % 200 FROM generate_series(1, 2000) g;
ANALYZE dims;

CREATE TABLE facts_col (k1 int NOT NULL, k2 int NOT NULL, val int NOT NULL);
INSERT INTO facts_col
SELECT ((g * 7919) % 2000) + 1, g % 100, g % 1000
FROM generate_series(1, 50000) g;
CREATE INDEX idx_col ON facts_col USING sift_col (k1, k2, val);
ANALYZE facts_col;

CREATE TABLE facts_tbl (k1 int NOT NULL, k2 int NOT NULL, val int NOT NULL) USING sift_table;
SELECT sift.table_set_option('tbl_lead_key_prune.facts_tbl', 'key_order', 'k1') \g /dev/null
INSERT INTO facts_tbl SELECT * FROM facts_col;
SELECT * FROM sift.maintain('tbl_lead_key_prune.facts_tbl') \g /dev/null
ANALYZE facts_tbl;

-- 1. Bidirectional EXCEPT ALL parity (sift_col vs sift_table vs PG baseline)
CREATE TEMP TABLE res_col AS
SELECT f.k2, sum(f.val) AS s
FROM tbl_lead_key_prune.facts_col f
JOIN tbl_lead_key_prune.dims d ON d.k1 = f.k1
WHERE d.k1 IN (7, 14)
GROUP BY f.k2;

CREATE TEMP TABLE res_tbl AS
SELECT f.k2, sum(f.val) AS s
FROM tbl_lead_key_prune.facts_tbl f
JOIN tbl_lead_key_prune.dims d ON d.k1 = f.k1
WHERE d.k1 IN (7, 14)
GROUP BY f.k2;

SET sift.enable_agg = off;
CREATE TEMP TABLE res_pg AS
SELECT f.k2, sum(f.val) AS s
FROM tbl_lead_key_prune.facts_col f
JOIN tbl_lead_key_prune.dims d ON d.k1 = f.k1
WHERE d.k1 IN (7, 14)
GROUP BY f.k2;
RESET sift.enable_agg;

SELECT count(*) AS col_minus_pg FROM (SELECT * FROM res_col EXCEPT ALL SELECT * FROM res_pg) x;
SELECT count(*) AS pg_minus_col FROM (SELECT * FROM res_pg  EXCEPT ALL SELECT * FROM res_col) x;
SELECT count(*) AS tbl_minus_pg FROM (SELECT * FROM res_tbl EXCEPT ALL SELECT * FROM res_pg) x;
SELECT count(*) AS pg_minus_tbl FROM (SELECT * FROM res_pg  EXCEPT ALL SELECT * FROM res_tbl) x;

-- 2. Both sift_col and sift_table must choose Custom Scan (Sift Aggregate)
DO $$
DECLARE
    line text;
    plan_col text := '';
    plan_tbl text := '';
BEGIN
    FOR line IN EXECUTE
        'EXPLAIN (COSTS ON) SELECT f.k2, sum(f.val) FROM tbl_lead_key_prune.facts_col f JOIN tbl_lead_key_prune.dims d ON d.k1 = f.k1 WHERE d.k1 IN (7, 14) GROUP BY f.k2'
    LOOP
        plan_col := plan_col || line || E'\n';
    END LOOP;

    FOR line IN EXECUTE
        'EXPLAIN (COSTS ON) SELECT f.k2, sum(f.val) FROM tbl_lead_key_prune.facts_tbl f JOIN tbl_lead_key_prune.dims d ON d.k1 = f.k1 WHERE d.k1 IN (7, 14) GROUP BY f.k2'
    LOOP
        plan_tbl := plan_tbl || line || E'\n';
    END LOOP;

    IF plan_col NOT LIKE '%Custom Scan (Sift Aggregate)%' THEN
        RAISE EXCEPTION 'sift_col did not choose Sift Aggregate:% %', E'\n', plan_col;
    END IF;
    IF plan_tbl NOT LIKE '%Custom Scan (Sift Aggregate)%' THEN
        RAISE EXCEPTION 'sift_table did not choose Sift Aggregate:% %', E'\n', plan_tbl;
    END IF;
END $$;

DROP SCHEMA tbl_lead_key_prune CASCADE;
