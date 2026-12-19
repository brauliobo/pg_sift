-- A keyed read of a scope whose pairs moved, or whose base has pending rows, answers like PostgreSQL from the
-- summary's pair checkpoint and probes only the edited members: it loads no map of the live pairs.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE links(m int NOT NULL, k int NOT NULL, active bool NOT NULL);
CREATE UNIQUE INDEX links_direct ON links(m, k) WHERE active;
INSERT INTO links SELECT m, (m - 1) / 512, true FROM generate_series(1, 4096) m;
CREATE TABLE facts AS SELECT m, date '2025-01-01' + m % 7 AS day, 'v' || m % 9 AS a, m % 17 AS x FROM generate_series(1, 4096) m;
VACUUM (FREEZE, ANALYZE) facts, links;
CREATE INDEX facts_base ON facts USING sift_col(m, day, a, x) WITH (key_order = 'm,day', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope(m, day) WITH (pairs = 'links(m,k) using links_direct', dims = 'a', measures = 'x', refresh = 'manual');
UPDATE links SET k = 2 WHERE m IN (1, 600);
INSERT INTO facts SELECT m, day + 1, a, x + 1 FROM facts WHERE m <= 256;
CREATE FUNCTION pg_temp.same(label text, q text, keyed bool DEFAULT true) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; maps bigint;
BEGIN
	PERFORM sift._test_mem_highwater(true);
	SET LOCAL sift.agg_force = on;
	EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text) FROM (%s) r', q) INTO a;
	SELECT coalesce(sum(begins), 0) INTO maps FROM sift._test_mem_highwater() WHERE scope = 'scope pair map';
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text) FROM (%s) r', q) INTO b;
	RETURN label || ': ' || CASE WHEN a = b THEN 'same' ELSE 'DIFF ' || a::text || ' vs ' || b::text END || CASE WHEN keyed THEN ', pair maps ' || maps ELSE '' END;
END $$;
SELECT pg_temp.same('moved out', 'SELECT count(*), sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k = 0)');
SELECT pg_temp.same('moved in', 'SELECT a, count(*), sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k = 2) GROUP BY a');
SELECT pg_temp.same('repeated', 'SELECT count(*), sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k IN (0, 1))');
SELECT pg_temp.same('every key', 'SELECT k, count(*), sum(x) FROM facts JOIN links USING (m) WHERE active GROUP BY k', false);
SELECT count(*) AS check_errors FROM sift.check('facts_scope', true);
DROP TABLE facts, links;
DROP EXTENSION pg_sift_test, pg_sift;
