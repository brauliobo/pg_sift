-- The backend's map of a part's column deltas, made for the few columns of an aggregate, serves a later scan of every column: the pages a later UPDATE adds to the chain for another
-- column are read for it, and the scan reads the new values back as the heap twin does (fuzz txn seed 95 --table).
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE w (k int PRIMARY KEY, tenant int NOT NULL, amount int NOT NULL, pad int NOT NULL DEFAULT 0) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO w (k, tenant, amount) SELECT g, g % 10, g FROM generate_series(1, 12000) g;
CREATE TABLE wh AS SELECT * FROM w;
VACUUM (FREEZE, ANALYZE) w;

CREATE FUNCTION stale() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM w FULL JOIN wh USING (k) WHERE w.tenant IS DISTINCT FROM wh.tenant OR w.amount IS DISTINCT FROM wh.amount $$;

BEGIN;
UPDATE w SET amount = amount + 1 WHERE k % 2 = 0;
UPDATE wh SET amount = amount + 1 WHERE k % 2 = 0;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexonlyscan = off;
EXPLAIN (COSTS OFF) SELECT count(*), sum(amount) FROM w WHERE k BETWEEN 100 AND 200;
SELECT count(*), sum(amount) FROM w WHERE k BETWEEN 100 AND 200;
UPDATE w SET tenant = tenant + 100 WHERE k % 3 = 1;
UPDATE wh SET tenant = tenant + 100 WHERE k % 3 = 1;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SELECT stale() AS stale_after_narrow_aggregate;
SELECT stale() AS stale_again;
COMMIT;
SELECT stale() AS stale_after_commit;

DROP TABLE w, wh;
DROP FUNCTION stale();
DROP EXTENSION pg_sift;
