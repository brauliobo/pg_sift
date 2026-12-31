-- Shared by agg/json_null_rows (Format 2) and agg/json_null_rows_f1 (Format 1): JSON null members through insert, update and compaction.
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

\ir base.sql

CREATE TABLE n_t (id int PRIMARY KEY, grp int, m jsonb, note text) WITH (autovacuum_enabled = false);
INSERT INTO n_t SELECT i, i % 5, CASE i % 4 WHEN 0 THEN '{"a": null, "b": 1}' WHEN 1 THEN '{"b": null}' ELSE jsonb_build_object('a', i % 10, 'b', i % 7) END,
	CASE i % 3 WHEN 0 THEN NULL WHEN 1 THEN '' ELSE 'n' || i % 4 END FROM generate_series(1, 3000) i;
CREATE INDEX n_t_col ON n_t USING sift_col (id, grp, m, note) WITH (paths = 'm.* float8');
VACUUM ANALYZE n_t;

-- the queries that end otherwise with the scan than with the normal plan
CREATE FUNCTION wrong() RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE q text; r text; off text;
BEGIN
	FOREACH r IN ARRAY ARRAY['id <= 3000', 'id > 9000', 'id IN (9001, 9002, 9005)', 'id = 9001', 'id = 9002', 'id = 9003', 'id = 9004', 'id = 9005', 'id = 9007'] LOOP
		FOREACH q IN ARRAY ARRAY[
			'SELECT count(*), sum((m ->> ''a'')::float8), count((m ->> ''a'')::float8), sum((m ->> ''b'')::float8) FROM n_t WHERE ' || r,
			'SELECT count(*), sum((m -> ''a'')::float8), max((m -> ''b'')::float8) FROM n_t WHERE ' || r,
			'SELECT grp, min((m ->> ''a'')::float8), max(m ->> ''a''), count(m ->> ''a'') FROM n_t WHERE ' || r || ' GROUP BY grp',
			'SELECT (m ->> ''a'')::float8 AS a, count(*) FROM n_t WHERE ' || r || ' GROUP BY 1',
			'SELECT count(*) FROM n_t WHERE (m ->> ''a'')::float8 > 1 AND ' || r,
			'SELECT note, count(*), count(note) FROM n_t WHERE ' || r || ' GROUP BY note'] LOOP
			off := runq(q, false);
			IF off IS DISTINCT FROM runq(q, true) THEN RETURN NEXT format('%s: off=%s on=%s', q, left(off, 80), left(runq(q, true), 80)); END IF;
		END LOOP;
	END LOOP;
END $$;
SELECT pushed('SELECT sum((m ->> ''a'')::float8) FROM n_t WHERE id = 1') AS pushed;
SELECT wrong() AS built;

-- fresh rows: nulls beside a value that has a payload, beside numbers, and alone
INSERT INTO n_t VALUES (9001, 0, '{"a": null, "b": 1}', NULL), (9002, 0, '{"a": "1.5", "b": null}', ''), (9003, 1, '{"a": 2.5}', 'x'), (9004, 1, '{}', NULL);
INSERT INTO n_t VALUES (9005, 2, '{"a": null}', NULL);
INSERT INTO n_t VALUES (9006, 2, NULL, NULL), (9007, 3, 'null', '');
SELECT pushed('SELECT sum((m ->> ''a'')::float8) FROM n_t WHERE id = 9001') AS pushed;
SELECT wrong() AS inserted;

-- a value becomes null, and a null becomes a value
UPDATE n_t SET m = jsonb_set(m, '{a}', 'null') WHERE id IN (9002, 9003);
UPDATE n_t SET m = '{"a": "7", "b": null}', note = 'y' WHERE id = 9005;
SELECT wrong() AS updated;

-- compaction, then fresh rows on compacted ones, then a VACUUM that rewrites both
SELECT sift.col_promote('n_t_col') >= 0 AS promoted;
SELECT wrong() AS promoted;
UPDATE n_t SET m = jsonb_set(m, '{b}', 'null') WHERE id > 9000 AND jsonb_typeof(m) = 'object';
DELETE FROM n_t WHERE id BETWEEN 200 AND 900;
SELECT wrong() AS updated_again;
VACUUM (INDEX_CLEANUP on) n_t;
SELECT status FROM sift.maintain('n_t_col');
SELECT wrong() AS compacted;
REINDEX INDEX n_t_col;
SELECT wrong() AS rebuilt;

DROP FUNCTION wrong();
DROP FUNCTION pushed(text), runq(text, bool), outcome, runs_in_scan;
DROP TABLE n_t;
