-- An UPDATE stages every sift_col index of its table in turn, and each index remembers the leaves its projections read: with several indexes (more than a backend remembers at
-- once, too) a change of a leaf one projection reads is never taken as a patch the projection may skip, and every projection answers as the heap does.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pl_same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_index text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_index;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_heap;
	RETURN CASE WHEN via_index = via_heap THEN 'same' ELSE 'DIFFERENT: ' || via_index || ' / ' || via_heap END;
END $$;

CREATE TABLE pl (id bigint, a int, b int, c int, pad text);
INSERT INTO pl SELECT i, i % 5, i % 7, i % 11, 'x' FROM generate_series(1, 3000) i;
CREATE INDEX pl_a ON pl USING sift_col (id, a) WITH (key_order = 'id');
CREATE INDEX pl_b ON pl USING sift_col (id, b) WITH (key_order = 'id');
CREATE INDEX pl_c ON pl USING sift_col (id, c) WITH (key_order = 'id');
CREATE INDEX by_a ON pl USING sift_preagg (a) INCLUDE (id) WITH (measures = 'count(*), sum(id)', base = 'pl_a');
CREATE INDEX by_b ON pl USING sift_preagg (b) INCLUDE (id) WITH (measures = 'count(*), sum(id)', base = 'pl_b');
CREATE INDEX by_c ON pl USING sift_preagg (c) INCLUDE (id) WITH (measures = 'count(*), sum(id)', base = 'pl_c');
-- eight more indexes, each with a preagg on pad: each UPDATE stages eleven indexes, past the eight a backend remembers at once, so they evict one another
DO $$ BEGIN FOR i IN 1..8 LOOP
	EXECUTE format('CREATE INDEX pl_x%s ON pl USING sift_col (id, pad) WITH (key_order = ''id'')', i);
	EXECUTE format('CREATE INDEX by_x%s ON pl USING sift_preagg (pad) INCLUDE (id) WITH (measures = ''count(*), sum(id)'', base = ''pl_x%s'')', i, i);
END LOOP; END $$;
VACUUM pl;
SELECT relation::text AS name, live_rows > 0 AS has_rows FROM sift.status() WHERE relation::text LIKE 'by_%' ORDER BY 1;

-- each UPDATE changes a leaf of one projection only, then of another; the others are patched where they may be
UPDATE pl SET a = a + 10 WHERE id % 3 = 0;
SELECT pl_same('SELECT a, count(*), sum(id) FROM pl GROUP BY a') AS by_a;
SELECT pl_same('SELECT b, count(*), sum(id) FROM pl GROUP BY b') AS by_b;
UPDATE pl SET b = b + 10 WHERE id % 4 = 0;
UPDATE pl SET c = c + 10, pad = 'y' WHERE id % 5 = 0;
SELECT pl_same('SELECT a, count(*), sum(id) FROM pl GROUP BY a') AS by_a;
SELECT pl_same('SELECT b, count(*), sum(id) FROM pl GROUP BY b') AS by_b;
SELECT pl_same('SELECT c, count(*), sum(id) FROM pl GROUP BY c') AS by_c;
SELECT pl_same('SELECT pad, count(*), sum(id) FROM pl GROUP BY pad') AS by_pad;
UPDATE pl SET a = a - 10, b = b - 10, c = c - 10 WHERE id % 7 = 0;
VACUUM pl;
SELECT pl_same('SELECT a, count(*), sum(id) FROM pl GROUP BY a') AS by_a;
SELECT pl_same('SELECT b, count(*), sum(id) FROM pl GROUP BY b') AS by_b;
SELECT pl_same('SELECT c, count(*), sum(id) FROM pl GROUP BY c') AS by_c;
SELECT pl_same('SELECT pad, count(*), sum(id) FROM pl GROUP BY pad') AS by_pad;

DROP TABLE pl;
DROP FUNCTION pl_same(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
