-- A projection that groups by a column and by date_trunc of it holds both on each stored row: a WHERE or a FILTER on the column tests the column, not its bucket. A sort projection
-- with a WHERE serves a generic plan only when the statement's constants imply it: a parameter proves nothing while the statement is planned, and a NULL one passes no row.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
\i test/common/sql/col/proj/base.sql

CREATE TABLE ev (id bigint, ts timestamp, v int);
CREATE INDEX ev_idx ON ev USING sift_col (id, ts, v) WITH (key_order = 'id', preagg = 'off');
INSERT INTO ev SELECT i, TIMESTAMP '2025-01-01' + (i % 60) * interval '1 day' + (i % 24) * interval '1 hour', i % 100 FROM generate_series(1, 6000) i;
VACUUM ev;
CREATE INDEX ev_ts_month ON ev USING sift_preagg (ts, date_trunc('month', ts)) INCLUDE (v) WITH (measures = 'count(*), sum(v)', granularity = 'granule', base = 'ev_idx');

SELECT q, p_same(q) FROM (VALUES
	('SELECT count(*), sum(v) FROM ev WHERE ts >= ''2025-01-15'''),
	('SELECT count(*) FILTER (WHERE ts >= ''2025-01-15''), sum(v) FROM ev'),
	('SELECT ts, count(*) FROM ev WHERE ts < ''2025-01-03'' GROUP BY ts')
) t(q) ORDER BY 1;
SELECT p_check('column and bucket served', p_uses('SELECT count(*), sum(v) FROM ev WHERE ts >= ''2025-01-15''', 'ev_ts_month'));

CREATE TABLE so (id bigint, g int, v bigint);
CREATE INDEX so_idx ON so USING sift_col (id, g, v) WITH (key_order = 'id');
INSERT INTO so SELECT i, i % 20, i % 1000 FROM generate_series(1, 20000) i;
VACUUM so;
CREATE INDEX so_hot ON so USING sift_proj (g, v, id) WITH (base = 'so_idx') WHERE g >= 0;
CREATE INDEX so_all ON so USING sift_proj (v, id) WITH (base = 'so_idx');

CREATE FUNCTION so_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	SET LOCAL enable_seqscan = off;
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF line ~ '(Projection|Source|Custom Scan \(Sift Projection)' THEN RETURN NEXT btrim(regexp_replace(line, '\(actual.*', '')); END IF;
	END LOOP;
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE hot(int) AS SELECT id FROM so WHERE g > $1 ORDER BY g, v, id LIMIT 3;
PREPARE all_v(bigint) AS SELECT id FROM so WHERE v = $1 ORDER BY v, id LIMIT 5;
SELECT so_plan('EXECUTE hot(12)');
SELECT so_plan('EXECUTE hot(-5)');
SELECT so_plan('EXECUTE all_v(7)');
SELECT so_plan('EXECUTE all_v(NULL)');
EXECUTE hot(-5);
EXECUTE hot(12);
EXECUTE all_v(NULL);
EXECUTE all_v(7);
RESET plan_cache_mode;
SELECT so_plan('SELECT id FROM so WHERE g > 12 ORDER BY g, v, id LIMIT 3');

DROP TABLE ev, so;
DROP FUNCTION so_plan(text), p_check(text, boolean), p_rows(text, boolean), p_rows_ordered(text, boolean), p_same(text), p_same_order(text, text), p_uses(text, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
