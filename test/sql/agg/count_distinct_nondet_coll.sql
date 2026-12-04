-- count(DISTINCT x) is count(*) where x is the last key of a unique index whose other keys the statement fixes to one value. A key of varchar is read through its cast to text: the
-- equality that fixes it, or the GROUP BY that holds it, counts only when it compares under the index's collation or a deterministic one. Under a nondeterministic collation 'a' and 'A'
-- are one value, and the rows of both keys are counted by their distinct id, as PostgreSQL counts them.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE COLLATION cd_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
CREATE TABLE cd (k varchar(16) COLLATE "C" NOT NULL, id int NOT NULL, PRIMARY KEY (k, id)) WITH (autovacuum_enabled = false);
CREATE INDEX cd_col ON cd USING sift_col (k, id);
INSERT INTO cd SELECT CASE WHEN g % 2 = 0 THEN 'a' ELSE 'A' END, g / 2 FROM generate_series(0, 3999) g;
VACUUM ANALYZE cd;
CREATE TABLE ct (k varchar(16) COLLATE "C" NOT NULL, id int NOT NULL, PRIMARY KEY (k, id)) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO ct SELECT * FROM cd;
ANALYZE ct;
CREATE TABLE cg (k varchar(16) COLLATE cd_ci NOT NULL, id int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX cg_key ON cg (k COLLATE "C", id);
INSERT INTO cg SELECT * FROM cd;
ANALYZE cg;
RESET client_min_messages;
EXPLAIN (COSTS OFF) SELECT count(DISTINCT id) FROM cd WHERE k = 'a' COLLATE cd_ci;
SELECT count(DISTINCT id) FROM cd WHERE k = 'a' COLLATE cd_ci;
SELECT count(DISTINCT id) FROM ct WHERE k = 'a' COLLATE cd_ci;
EXPLAIN (COSTS OFF) SELECT k::text, count(DISTINCT id) FROM cg GROUP BY k::text;
SELECT k::text, count(DISTINCT id) FROM cg GROUP BY k::text;
-- the collation of the index fixes the key: one id a key, and count(*) is the answer
SELECT count(DISTINCT id) FROM cd WHERE k = 'a';
SET sift.enable_agg = off;
SELECT count(DISTINCT id) FROM cd WHERE k = 'a' COLLATE cd_ci;
SELECT k::text, count(DISTINCT id) FROM cg GROUP BY k::text;
RESET sift.enable_agg;
DROP TABLE cd, ct, cg;
DROP COLLATION cd_ci;
