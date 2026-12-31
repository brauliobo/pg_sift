-- Two different rows at one address, as older versions could store them when VACUUM offered a used block again: sift.check tells them from copies of one row, and VACUUM FULL separates them.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE TABLE shared (id int, note text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO shared SELECT g, 'old ' || g FROM generate_series(1, 5) g;
DELETE FROM shared WHERE id = 5;
SET sift.test_dsm_fail = 'recycle_used_blocks';
VACUUM shared;
VACUUM shared;
RESET sift.test_dsm_fail;
\c -
SET client_min_messages = warning;
INSERT INTO shared SELECT g, 'new ' || g FROM generate_series(101, 105) g;
SELECT count(*) AS rows, count(DISTINCT ctid) AS addresses FROM shared;
SELECT problem, regexp_replace(detail, '\([0-9]+,[0-9]+\)', '(b,o)') AS detail FROM sift.check('shared');

-- what docs/OPERATIONS.md says to compare: the keys, or without a key all columns
BEGIN;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_indexonlyscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_tidscan = off;
SELECT count(*) AS stored, count(DISTINCT id) AS keys, array_agg(id ORDER BY id) AS ids FROM shared GROUP BY ctid HAVING count(*) > 1 ORDER BY ids;
SELECT v.key FROM shared t, jsonb_each_text(to_jsonb(t)) v
WHERE ctid IN (SELECT ctid FROM shared GROUP BY ctid HAVING count(*) > 1)
GROUP BY t.ctid, v.key HAVING count(DISTINCT v.value) > 1 ORDER BY t.ctid, v.key;
COMMIT;

VACUUM FULL shared;
CREATE UNIQUE INDEX ON shared (id);
SELECT count(*) AS rows, count(DISTINCT ctid) AS addresses FROM shared;
SET enable_seqscan = off;
SELECT * FROM shared WHERE id IN (2, 102) ORDER BY id;
SELECT count(*) AS problems FROM sift.check('shared', true);

DROP TABLE shared;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
