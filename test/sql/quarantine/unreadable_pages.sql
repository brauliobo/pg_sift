-- With sift.on_corruption = error, each page of an index is made unreadable in turn: a query that reads it fails, and every other query has the answer of the heap. No query returns an answer that
-- lacks what the page holds. In both formats
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.on_corruption = error;
\ir test/common/sql/core/twins.sql
CREATE TABLE items (id int, grp int, d date, t timestamp, val bigint, num numeric(12, 2), name text, js jsonb);
INSERT INTO items SELECT i, i % 7, date '2024-01-01' + i / 100, timestamp '2024-01-01' + i * interval '7 min', hashint8(i) % 1000, (i % 500) / 4.0, chr(65 + i % 26) || ' ' || i % 90,
	jsonb_build_object('list', jsonb_build_array(jsonb_build_object('k', 'k' || i % 50, 'v', i % 300), jsonb_build_object('k', 'x' || i % 9, 'v', i % 11))) FROM generate_series(1, 12000) i;
SELECT twin_make('items', $$paths = 'js.list[].k text, js.list[].v int8', preagg = 'cube(grp, d: val) rollup(js.list[].k)'$$, 'grp, d, t, val, num, name, js');
SELECT twin_run('DELETE FROM items@ WHERE id % 50 = 0');
VACUUM (ANALYZE) items_f1, items_f2;
SELECT twin_run('UPDATE items@ SET val = val + 1 WHERE id % 997 = 0');
CREATE TABLE cases (n int, q text);
INSERT INTO cases SELECT row_number() OVER (), q FROM unnest(ARRAY[
	'SELECT count(*), sum(val), min(t), max(name) FROM items@',
	'SELECT grp, d, count(*), sum(val) FROM items@ GROUP BY 1, 2',
	'SELECT date_trunc(''month'', d), count(*), sum(val) FROM items@ GROUP BY 1',
	'SELECT grp, count(*) FILTER (WHERE val > 500), sum(num) FROM items@ WHERE num > 10 AND d < ''2024-04-01'' GROUP BY 1',
	'SELECT grp, count(DISTINCT name), count(DISTINCT val) FROM items@ GROUP BY 1',
	'SELECT count(*), sum(val) FROM items@ WHERE name ILIKE ''%b 1%''',
	'SELECT val, id FROM items@ ORDER BY val DESC, id LIMIT 7',
	'SELECT e->>''k'', count(*), sum((e->>''v'')::int8) FROM items@, jsonb_array_elements(js->''list'') e GROUP BY 1']) q;
SELECT twin_changed();

CREATE FUNCTION sweep(kind text, OUT pages bigint, OUT unread bigint, OUT failed_queries bigint, OUT wrong text) LANGUAGE plpgsql AS $$
DECLARE c record; index regclass := format('items_%s_col', kind); b bigint; page_type int; got text; want text[]; failed boolean;
BEGIN
	PERFORM twin_sift(false);
	SELECT array_agg(twin_answer(twin_name(q, '_' || kind), true) ORDER BY n) INTO want FROM cases;
	PERFORM twin_sift(true);
	pages := pg_relation_size(index) / 8192; unread := 0; failed_queries := 0; wrong := '';
	FOR b IN 0 .. pages - 1 LOOP
		SELECT type INTO page_type FROM sift._test_page(index, b);
		PERFORM sift._test_poke(index, b, 8176, 9, 2);
		failed := false;
		FOR c IN SELECT n, twin_name(q, '_' || kind) AS q FROM cases ORDER BY n LOOP
			got := twin_answer(c.q, true);
			IF got ~ '^XX00' THEN failed_queries := failed_queries + 1; failed := true;
			ELSIF got IS DISTINCT FROM want[c.n] THEN wrong := wrong || format(' page %s query %s: %s', b, c.n, left(got, 80)); END IF;
		END LOOP;
		PERFORM sift._test_poke(index, b, 8176, page_type, 2);
		IF failed THEN unread := unread + 1; END IF;
	END LOOP;
END $$;
SELECT kind, unread > pages / 3 AS most_pages_are_read, failed_queries > pages AS queries_fail, coalesce(nullif(wrong, ''), 'none') AS wrong FROM unnest('{f1,f2}'::text[]) kind, sweep(kind);
SELECT twin_changed();
SELECT count(*) AS quarantined FROM sift.quarantine;

DROP FUNCTION sweep(text);
DROP TABLE items, items_f1, items_f2, cases;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
