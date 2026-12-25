SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 2;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_lin_par (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    val int NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);

INSERT INTO facts_lin_par
SELECT i, 1 + (i % 5), (i % 100) + 1
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) facts_lin_par;

CREATE INDEX preagg_lin_par ON facts_lin_par
    USING sift_preagg (k1)
    WITH (granularity = 'granule', measures = 'sum(val)', refresh = 'manual');

UPDATE facts_lin_par SET val = 999 WHERE id = 10;
VACUUM (FREEZE) facts_lin_par;

DELETE FROM facts_lin_par WHERE id = 20000;
VACUUM facts_lin_par;

SELECT busy, status FROM sift.maintain('preagg_lin_par');

SELECT count(*) AS check_issues FROM sift.check('preagg_lin_par');

SET sift.enable_agg = on;
CREATE TEMP TABLE _lin_par_on AS
    SELECT k1, count(*) AS cnt, sum(val) AS sv
    FROM facts_lin_par GROUP BY 1;
SET sift.enable_agg = off;
CREATE TEMP TABLE _lin_par_off AS
    SELECT k1, count(*) AS cnt, sum(val) AS sv
    FROM facts_lin_par GROUP BY 1;
RESET sift.enable_agg;

SELECT count(*) AS parity_diff FROM (
    (TABLE _lin_par_on EXCEPT ALL TABLE _lin_par_off)
    UNION ALL
    (TABLE _lin_par_off EXCEPT ALL TABLE _lin_par_on)
) d;

DROP TABLE _lin_par_on, _lin_par_off;
DROP TABLE facts_lin_par CASCADE;
