-- sift.workers reports due for derived indexes and sift_table, populates
-- worker_history columns for sift_table, and manual sift.maintain() records
-- last_trigger = 'manual' on sift_col and sift_table.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE TABLE wo_facts (
	id int PRIMARY KEY,
	k1 int NOT NULL,
	c1 int NOT NULL,
	c2 int NOT NULL
);

CREATE TABLE wo_dims (
	id int NOT NULL,
	c1 int NOT NULL
) USING sift_table;

INSERT INTO wo_facts
SELECT i, i, i % 4, i % 10
FROM generate_series(1, 500) AS i;

INSERT INTO wo_dims
SELECT i, i % 4
FROM generate_series(1, 500) AS i;

CREATE INDEX wo_col ON wo_facts USING sift_col (id, k1, c1, c2)
	WITH (key_order = 'k1', preagg = 'off', track_changes = 'ctid');

CREATE INDEX wo_pa ON wo_facts USING sift_preagg (c1) INCLUDE (c2);

-- Mutate both tables and run manual sift.maintain() on wo_col and wo_dims.
INSERT INTO wo_facts VALUES (501, 501, 1, 9);
INSERT INTO wo_dims VALUES (501, 1);

SELECT status FROM sift.maintain('wo_col');
SELECT status FROM sift.maintain('wo_dims');

-- Dirty wo_dims again so it has pending work for due.
INSERT INTO wo_dims VALUES (502, 2);

SELECT relation::text, kind,
	   due IS NOT NULL AS has_due,
	   due,
	   runs >= 1 AS has_runs,
	   last_trigger,
	   last_ok IS NOT NULL AS has_last_ok,
	   last_job,
	   last_ms >= 0 AS has_last_ms,
	   failures_total
FROM sift.workers
WHERE relation IN ('wo_col'::regclass, 'wo_pa'::regclass, 'wo_dims'::regclass)
ORDER BY relation::text COLLATE "C";

-- Refresh wo_pa and verify its due clears.
SELECT status FROM sift.maintain('wo_pa');
SELECT relation::text, due, last_trigger
FROM sift.workers
WHERE relation = 'wo_pa'::regclass;

DROP TABLE wo_dims;
DROP TABLE wo_facts;
DROP EXTENSION pg_sift;
