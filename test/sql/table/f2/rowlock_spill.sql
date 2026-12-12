-- A transaction that takes more row locks than the backend keeps in memory spills them to sorted runs on disk (FOR UPDATE takes the relation instead): a savepoint
-- rolled back reads the runs back for its own locks, a commit and an abort settle every run, and the rows and their versions stay what the statements made them.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE rl (k int PRIMARY KEY, v int) USING sift_table WITH (autovacuum_enabled = false);
-- 140000 rows make two spilled runs and a tail: a transaction spills its row locks every 65536 (TOUCHED_SPILL_AT), which no sift.test_* knob lowers
INSERT INTO rl SELECT g, g % 7 FROM generate_series(1, 140000) g;

BEGIN;
SELECT count(*) AS key_shared FROM (SELECT k FROM rl FOR KEY SHARE) s;
SAVEPOINT a;
SELECT count(*) AS no_key_updated FROM (SELECT k FROM rl WHERE k <= 10 FOR NO KEY UPDATE) s;
UPDATE rl SET v = v + 100 WHERE k <= 5;
ROLLBACK TO a;
UPDATE rl SET v = v + 1 WHERE k % 1000 = 0;
COMMIT;

BEGIN;
SELECT count(*) AS shared FROM (SELECT k FROM rl WHERE v < 7 FOR SHARE) s;
ROLLBACK;

BEGIN;
SELECT count(*) AS no_key_updated FROM (SELECT k FROM rl FOR NO KEY UPDATE) s;
UPDATE rl SET v = v + 10 WHERE k % 20000 = 1;
COMMIT;

SELECT count(*) AS total, sum(v) AS sum_v, count(*) FILTER (WHERE v >= 7) AS bumped, max(v) AS max_v FROM rl;
SELECT count(*) AS bad FROM sift.check('rl'::regclass);
DROP TABLE rl;
