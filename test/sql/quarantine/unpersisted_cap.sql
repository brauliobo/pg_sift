-- QuarShm (quarantine_entries=2): never silently evicts !persisted entries when full; at_limit entries stay out of service and over_limit spills to local backend protection.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.on_corruption = quarantine;
SET sift.test_limits = 'quarantine_entries=2';
SELECT count(*) >= 0 AS registry_ready FROM sift._quarantine();

CREATE TEMP TABLE u1 (id int, v int);
CREATE TEMP TABLE u2 (id int, v int);
CREATE TEMP TABLE u3 (id int, v int);
INSERT INTO u1 SELECT i, i % 7 FROM generate_series(1, 20000) i;
INSERT INTO u2 SELECT i, i % 7 FROM generate_series(1, 20000) i;
INSERT INTO u3 SELECT i, i % 7 FROM generate_series(1, 20000) i;
CREATE INDEX u1_idx ON u1 USING sift_col (id, v);
CREATE INDEX u2_idx ON u2 USING sift_col (id, v);
CREATE INDEX u3_idx ON u3 USING sift_col (id, v);
ANALYZE u1;
ANALYZE u2;
ANALYZE u3;

-- u1 and u2 fill the 2-entry QuarShm with !persisted entries
SELECT sift._test_poke('u1_idx', 3, 8176, 9, 2);
SELECT sift_helpers.statement_outcome($$ SELECT count(*) FROM u1 WHERE v = 3 $$, ': ') AS detecting_u1;
SELECT sift._test_poke('u2_idx', 3, 8176, 9, 2);
SELECT sift_helpers.statement_outcome($$ SELECT count(*) FROM u2 WHERE v = 3 $$, ': ') AS detecting_u2;
SELECT index, persisted FROM sift.quarantine ORDER BY 1;

-- u3 arrives when QuarShm is saturated with !persisted entries: u1 and u2 MUST NOT be evicted
SELECT sift._test_poke('u3_idx', 3, 8176, 9, 2);
SELECT sift_helpers.statement_outcome($$ SELECT count(*) FROM u3 WHERE v = 3 $$, ': ') AS detecting_u3;
SELECT count(*) AS preserved_in_shm, bool_and(NOT persisted) AS all_unpersisted FROM sift.quarantine WHERE index IN ('u1_idx'::regclass, 'u2_idx'::regclass);

-- All three damaged indexes stay out of service and return exact heap answers
EXPLAIN (COSTS OFF) SELECT count(*) FROM u1 WHERE v = 3;
EXPLAIN (COSTS OFF) SELECT count(*) FROM u2 WHERE v = 3;
EXPLAIN (COSTS OFF) SELECT count(*) FROM u3 WHERE v = 3;
SELECT (SELECT count(*) FROM u1 WHERE v = 3) AS u1_rows, (SELECT count(*) FROM u2 WHERE v = 3) AS u2_rows, (SELECT count(*) FROM u3 WHERE v = 3) AS u3_rows;

RESET sift.test_limits;
DROP TABLE u1, u2, u3;
SELECT count(*) >= 0 AS registry_reaped FROM sift._quarantine();
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
