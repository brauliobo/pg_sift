-- ORDER BY ... LIMIT on columns, expressions and several keys, with one to four filter columns and OFFSET: the heap's rows in the heap's order, in both formats
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/core/twins.sql
CREATE TABLE items (id int, k1 int, k2 int, val float8, tag text, day date, flag bool);
INSERT INTO items SELECT i, (i * 7919) % 101, i % 13, CASE WHEN i % 37 = 0 THEN NULL ELSE ((i * 31) % 997) / 8.0 END, 't' || (i * 17) % 23, DATE '2025-01-01' + (i * 11) % 90, i % 3 = 0 FROM generate_series(1, 2000) i;
SELECT twin_make('items', $$key_order = 'id'$$);
ANALYZE items;
SELECT o, w, twin(format('SELECT id, k1, val FROM items@ %s ORDER BY %s', w, o))
FROM unnest(ARRAY['id LIMIT 10', 'val DESC NULLS LAST, id LIMIT 7', 'val NULLS FIRST, id LIMIT 60 OFFSET 5', 'k1 + k2, id LIMIT 12', '-val, id LIMIT 9', 'abs(k1 - 50) DESC, id LIMIT 11',
		'k1 * 2 + 1 DESC, val, id LIMIT 8', 'tag, id DESC LIMIT 15', 'lower(tag) DESC, id LIMIT 6', 'date_trunc(''month'', day), k2, id LIMIT 10', 'flag, k1, id LIMIT 13 OFFSET 700', 'coalesce(val, -1), id LIMIT 60']) WITH ORDINALITY os(o, n),
	unnest(ARRAY['', 'WHERE k1 = 7', 'WHERE k1 > 40 AND k2 = 3', 'WHERE k1 > 20 AND k2 < 9 AND flag', 'WHERE k1 > 20 AND k2 < 9 AND NOT flag AND tag > ''t15''', 'WHERE k1 < 0']) WITH ORDINALITY ws(w, m)
ORDER BY n, m;
DROP TABLE items, items_f1, items_f2;
DROP FUNCTION twin_name(text, text), twin_run(text, text[]), twin_changed(text[]), twin(text, bool, text[]), twin_answer(text, bool), twin_make(text, text, text), twin_sift(bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
