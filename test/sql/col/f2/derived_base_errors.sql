-- Specific error messages when a pinned WITH (base = '...') index is rejected.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.on_corruption = quarantine;
SET client_min_messages = warning;

CREATE TABLE items (id int, grp int, val int, extra int);
INSERT INTO items SELECT i, i % 7, i % 100, i % 5 FROM generate_series(1, 2000) i;

-- 1. Missing required column
CREATE INDEX items_col ON items USING sift_col (id, grp, val);
ANALYZE items;
CREATE INDEX items_missing_col ON items USING sift_preagg (grp, extra) WITH (measures = 'count(*)', base = 'items_col');

-- 2. Partial base predicate does not cover derived predicate
CREATE INDEX items_partial ON items USING sift_col (id, grp, val) WHERE grp > 2;
CREATE INDEX items_pred_mismatch ON items USING sift_preagg (grp) WITH (measures = 'count(*)', base = 'items_partial');

-- 3. Format 1 base index
SET sift.test_create_format1 = on;
CREATE INDEX items_f1 ON items USING sift_col (id, grp, val);
SET sift.test_create_format1 = off;
CREATE INDEX items_on_f1 ON items USING sift_preagg (grp) WITH (measures = 'count(*)', base = 'items_f1');

-- 4. Quarantined Format 2 base index
SELECT sift._test_poke('items_col', 3, 8176, 9, 2);
SELECT sift_helpers.statement_outcome($$ SELECT count(*) FROM items WHERE grp = 3 $$, ': ') AS triggered_quarantine;
CREATE INDEX items_on_quar ON items USING sift_preagg (grp) WITH (measures = 'count(*)', base = 'items_col');

-- Cleanup
DROP TABLE items;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
