CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;

CREATE TABLE maintain_delta_window (id int PRIMARY KEY, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO maintain_delta_window SELECT i, i FROM generate_series(1, 30000) i;
SELECT busy FROM sift.table_maintain('maintain_delta_window');
-- Leave clean granules before a granule with more than 2048 patches.
UPDATE maintain_delta_window SET v = v + 1 WHERE id BETWEEN 17000 AND 19048;
INSERT INTO maintain_delta_window SELECT i, i FROM generate_series(30001, 40000) i;
SELECT count(*), sum(v) FROM maintain_delta_window;
SELECT busy FROM sift.table_maintain('maintain_delta_window');
SELECT count(*), sum(v) FROM maintain_delta_window;
SELECT count(*) AS check_problems FROM sift.check('maintain_delta_window', true);

DROP TABLE maintain_delta_window;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
