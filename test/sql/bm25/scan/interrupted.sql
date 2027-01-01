-- An index scan that ended with an error, was cancelled or runs again leaves nothing behind for the next one
SET client_min_messages = warning;
-- the custom scan has its own tests; here the index answers through bitmaps and, for ON CONFLICT, row by row
SET sift.enable_scan = off;
SET enable_seqscan = off;
SET enable_indexscan = off;

CREATE TABLE docs (id int PRIMARY KEY, body text);
INSERT INTO docs SELECT i, 'common ' || CASE i % 3 WHEN 0 THEN 'red' WHEN 1 THEN 'green' ELSE 'blue' END || ' item' || i
FROM generate_series(1, 3000) i;
CREATE INDEX docs_idx ON docs USING sift (body);
CREATE TABLE asked (n int, q text);
INSERT INTO asked VALUES (1, 'red'), (2, NULL), (3, 'item7 OR item8'), (4, 'nothing'), (5, 'common NOT red'), (6, 'red');
ANALYZE docs, asked;

-- the same scan runs once for each outer row, also for NULL and for a query without a match
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
CREATE FUNCTION pg_temp.plan_has(query text, node text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || query LOOP
		IF line LIKE '%' || node || '%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
SELECT pg_temp.plan_has('SELECT n, (SELECT count(*) FROM docs WHERE body @@> q) FROM asked', 'Bitmap Index Scan on docs_idx') AS uses_index;
SELECT n, q, (SELECT count(*) FROM docs WHERE body @@> q) AS found FROM asked ORDER BY n;

-- an error while the bitmap is read ends the scan without amendscan
SELECT 1 / (id - 7) FROM docs WHERE body @@> 'item7';
SELECT count(*) FROM docs WHERE body @@> 'item7';

-- an error inside the scan, in a subtransaction, with another scan of the index open
BEGIN;
DECLARE open_scan CURSOR FOR SELECT id FROM docs WHERE body @@> 'item1 OR item2 OR item3' ORDER BY id;
FETCH 1 FROM open_scan;
SAVEPOINT s;
SELECT count(*) FROM docs WHERE body @@> '"unclosed';
ROLLBACK TO s;
SELECT count(*) FROM docs WHERE body @@> '/(/';
ROLLBACK TO s;
FETCH ALL FROM open_scan;
SELECT count(*) FROM docs WHERE body @@> 'green';
COMMIT;

-- a cancel that is pending when the scan starts: the key of the scan sends it
CREATE FUNCTION cancel_self(int) RETURNS bool LANGUAGE internal STABLE STRICT AS 'pg_cancel_backend';
BEGIN;
SAVEPOINT s;
SELECT (SELECT count(*) FROM docs WHERE body @@> CASE WHEN cancel_self(p.pid) THEN 'common' END)
FROM (SELECT pg_backend_pid() AS pid OFFSET 0) p;
ROLLBACK TO s;
SELECT count(*) FROM docs WHERE body @@> 'common';
COMMIT;
SELECT count(*) FROM docs WHERE body @@> 'common';

-- the rows of a unique key: again after an error in the same transaction
CREATE TABLE codes (id int, code text);
CREATE UNIQUE INDEX codes_idx ON codes USING sift (code);
INSERT INTO codes SELECT i, 'code' || i FROM generate_series(1, 50) i;
BEGIN;
SAVEPOINT s;
SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
INSERT INTO codes VALUES (100, 'code7') ON CONFLICT (code) DO UPDATE SET id = 1 / (codes.id - 7)
\else
UPDATE codes SET id = 1 / (id - 7) WHERE code @@> 'code7'
\endif
\g
ROLLBACK TO s;
\if :pg18
INSERT INTO codes VALUES (100, 'code7'), (101, 'new') ON CONFLICT (code) DO UPDATE SET id = codes.id + 1000
\else
MERGE INTO codes USING (VALUES (100, 'code7'), (101, 'new')) AS src(id, code) ON codes.code @@> src.code
WHEN MATCHED THEN UPDATE SET id = codes.id + 1000
WHEN NOT MATCHED THEN INSERT VALUES (src.id, src.code)
\endif
RETURNING codes.id, codes.code;
COMMIT;
SELECT count(*), max(id) FROM codes;

-- the equality of a unique key is no search
SELECT id FROM codes WHERE code OPERATOR(sift.===) 'code8';

DROP TABLE docs, asked, codes;
DROP FUNCTION cancel_self(int);
