-- A lossy bitmap heap scan (work_mem of 64kB) of a Format 2 sift_table whose sealed parts carry column deltas: the UPDATEs of a non-key column keep the addresses of the rows, and the
-- scan that rechecks every row of a lossy page reads the values of the deltas. The answers are the heap's and those of a sequential scan of the same table, alone and as the inner side
-- of a nested loop that scans it again for each outer row; an UPDATE through the lossy bitmap writes deltas too.
-- Before 18 a sift_table offers no bitmap scan (src/table/am.c), so there is nothing lossy to test
SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = off;
CREATE TABLE blc_h (id int PRIMARY KEY, tag int, v int, note text) WITH (autovacuum_enabled = false);
CREATE TABLE blc_t (id int PRIMARY KEY, tag int, v int, note text) USING sift_table WITH (autovacuum_enabled = false);
-- 300000 rows: about 1030 vblocks match a tag, more than the bitmap of 64kB (the least work_mem) holds exactly, so its pages go lossy
INSERT INTO blc_h SELECT g, g % 7, g, 'n' || g FROM generate_series(1, 300000) g;
INSERT INTO blc_t SELECT * FROM blc_h;
CREATE INDEX ON blc_h (tag);
CREATE INDEX ON blc_t (tag);
SELECT busy FROM sift.table_maintain('blc_t');
ANALYZE blc_h, blc_t;
CREATE TABLE blc_addr AS SELECT id, ctid AS addr FROM blc_t WHERE id % 1000 = 0;

UPDATE blc_h SET v = v + 1000000 WHERE id % 5 = 0;
UPDATE blc_t SET v = v + 1000000 WHERE id % 5 = 0;
UPDATE blc_h SET note = 'changed' WHERE id % 13 = 0;
UPDATE blc_t SET note = 'changed' WHERE id % 13 = 0;
SELECT count(*) AS moved FROM blc_t t JOIN blc_addr a USING (id) WHERE t.ctid <> a.addr;

CREATE FUNCTION blc_lossy(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'Heap Blocks:.*lossy=[1-9]' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
-- the answer of q with a bitmap scan (lossy) and with a sequential scan
CREATE FUNCTION blc_answer(q text, bitmap bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('enable_seqscan', CASE WHEN bitmap THEN 'off' ELSE 'on' END, true);
	PERFORM set_config('enable_bitmapscan', CASE WHEN bitmap THEN 'on' ELSE 'off' END, true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	PERFORM set_config('enable_hashjoin', 'off', true);
	PERFORM set_config('enable_mergejoin', 'off', true);
	PERFORM set_config('enable_material', 'off', true);
	PERFORM set_config('work_mem', '64kB', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, '';'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION blc_same(q text, OUT lossy bool, OUT as_heap bool, OUT as_seqscan bool) LANGUAGE plpgsql AS $$
DECLARE b text;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	PERFORM set_config('enable_hashjoin', 'off', true);
	PERFORM set_config('enable_mergejoin', 'off', true);
	PERFORM set_config('enable_material', 'off', true);
	PERFORM set_config('work_mem', '64kB', true);
	lossy := blc_lossy(format(q, 'blc_t'));
	b := blc_answer(format(q, 'blc_t'), true);
	as_heap := b = blc_answer(format(q, 'blc_h'), true);
	as_seqscan := b = blc_answer(format(q, 'blc_t'), false);
END $$;

SELECT q.name, s.*
FROM (VALUES
	('rows of a tag', 'SELECT id, v, note FROM %s WHERE tag = 5 AND id %% 97 = 0'),
	('nested loop',   'SELECT o.tag, count(*), sum(t.v), count(*) FILTER (WHERE t.note = ''changed'') FROM (VALUES (1), (6)) o(tag) JOIN %s t ON t.tag = o.tag GROUP BY o.tag')
) q(name, q), LATERAL blc_same(q.q) s
ORDER BY q.name;

-- an UPDATE whose rows come from the lossy bitmap writes column deltas: the addresses stay, the values are the heap's
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL work_mem = '64kB';
SELECT blc_lossy('SELECT id FROM blc_t WHERE tag = 2') AS update_reads_lossy;
UPDATE blc_t SET v = -v WHERE tag = 2;
COMMIT;
UPDATE blc_h SET v = -v WHERE tag = 2;
SELECT count(*) AS moved FROM blc_t t JOIN blc_addr a USING (id) WHERE t.ctid <> a.addr;
SELECT q.name, s.*
FROM (VALUES
	('negated tag', 'SELECT count(*), sum(v) FROM %s WHERE tag = 2'),
	('nested loop', 'SELECT o.tag, count(*), sum(t.v) FROM (VALUES (2), (4)) o(tag) JOIN %s t ON t.tag = o.tag GROUP BY o.tag')
) q(name, q), LATERAL blc_same(q.q) s
ORDER BY q.name;
SELECT count(*) AS problems FROM sift.check('blc_t'::regclass);

DROP TABLE blc_h, blc_t, blc_addr;
DROP FUNCTION blc_same(text), blc_answer(text, bool), blc_lossy(text);
\endif
