-- The vector expressions that write a register in place and the kernels that read what a NULL row leaves: each case keeps the answer, or the error, of the
-- normal plan. r9_vexpr_jsonb_alias: ->> of a constant document, and of a jsonb column or a document a register computed in place (COALESCE, CASE) of a
-- sift_table, over tables of 1 to 65 rows, around a word of the batch bitmaps. r9_vexpr_cal_inf_alias: EXTRACT and date_trunc of a COALESCE, computed in
-- place, of +-infinity. r9_vexpr_strmatch_err_tail: a LIKE whose pattern raises for one row past the first word. r9_vexpr_substr_multibyte: substr of
-- multibyte strings. r9_unnest_null_strview: an element test of a long string over objects without the key (NULL slots); kind is a text member, so != is
-- tested in the scan too.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TIME ZONE 'UTC';
\ir test/common/sql/agg/base.sql

CREATE FUNCTION same(q text) RETURNS bool LANGUAGE sql AS $$ SELECT outcome(q, true) = outcome(q, false) $$;

-- r9_vexpr_jsonb_alias
SELECT jsonb_object_agg('k' || i, CASE WHEN i % 2 = 0 THEN 'value_longer_than_12_bytes_' || i ELSE 'v' || i END)::text AS doc FROM generate_series(0, 7) i \gset
CREATE TABLE docs (id int, d1 jsonb, d2 jsonb, k text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE jsonb_alias (n int, tag text, pushed bool, same bool);
SET r9.doc = :'doc';
DO $$
DECLARE
	doc text := current_setting('r9.doc');
	q text;
	t text;
BEGIN
	FOR n IN 1..65 LOOP
		TRUNCATE docs;
		INSERT INTO docs SELECT i, CASE WHEN i % 3 = 0 THEN NULL ELSE jsonb_build_object('k' || (i % 8), 'first_value_longer_than_12_' || i) END,
			jsonb_build_object('k' || (i % 8), 'second_row_value', 'k0', 'v'), 'k' || (i % 8)
		FROM generate_series(1, n) i;
		FOR t, q IN VALUES
			('const', format('SELECT id FROM docs WHERE (%L::jsonb ->> k) LIKE %L ORDER BY id LIMIT 100', doc, 'v%')),
			('coalesce', 'SELECT id FROM docs WHERE (COALESCE(d1, d2) ->> k) = ''second_row_value'' ORDER BY id LIMIT 100'),
			('case', 'SELECT id FROM docs WHERE (CASE WHEN id % 2 = 0 THEN d1 ELSE d2 END ->> k) IS NOT NULL ORDER BY id LIMIT 100'),
			('column', 'SELECT id FROM docs WHERE (d2 ->> k) = ''second_row_value'' ORDER BY id LIMIT 100')
		LOOP
			INSERT INTO jsonb_alias VALUES (n, t, runs_in_scan(q), same(q));
		END LOOP;
	END LOOP;
END $$;
SELECT tag, bool_or(pushed) AS pushed, bool_and(same) AS same, count(*) AS sizes FROM jsonb_alias GROUP BY tag ORDER BY tag;

-- r9_vexpr_cal_inf_alias
CREATE TABLE cal (id int, t1 timestamp, t2 timestamp, z1 timestamptz, z2 timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO cal SELECT i,
	CASE WHEN i % 5 = 0 THEN NULL WHEN i % 7 = 0 THEN 'infinity' WHEN i % 11 = 0 THEN '-infinity' ELSE timestamp '2020-01-01' + i * interval '13 hours' END,
	CASE WHEN i % 3 = 0 THEN 'infinity' ELSE timestamp '2021-06-01' + i * interval '1 day' END,
	CASE WHEN i % 5 = 0 THEN NULL WHEN i % 7 = 0 THEN 'infinity' WHEN i % 11 = 0 THEN '-infinity' ELSE timestamptz '2020-01-01' + i * interval '13 hours' END,
	CASE WHEN i % 3 = 0 THEN '-infinity' ELSE timestamptz '2021-06-01' + i * interval '1 day' END
FROM generate_series(1, 3000) i;
CREATE INDEX cal_col ON cal USING sift_col (id, t1, t2, z1, z2);
VACUUM (FREEZE, ANALYZE) cal;
SELECT c.tag, runs_in_scan(c.q) AS pushed, same(c.q) AS same
FROM (VALUES
	('year_pos_inf', 'SELECT count(*) FROM cal WHERE EXTRACT(YEAR FROM COALESCE(t1, t2)) > 3000'),
	('year_neg_inf', 'SELECT count(*) FROM cal WHERE EXTRACT(YEAR FROM COALESCE(t1, t2)) < 0'),
	('epoch_inf', 'SELECT count(*) FROM cal WHERE EXTRACT(EPOCH FROM COALESCE(t1, t2)) > 1e12'),
	('year_groups', 'SELECT EXTRACT(YEAR FROM COALESCE(t1, t2)) y, count(*) FROM cal GROUP BY 1'),
	('trunc_tz_pos', 'SELECT count(*) FROM cal WHERE date_trunc(''month'', COALESCE(z1, z2)) > timestamptz ''3000-01-01'''),
	('trunc_tz_neg', 'SELECT count(*) FROM cal WHERE date_trunc(''month'', COALESCE(z1, z2)) < timestamptz ''1000-01-01'''),
	('trunc_tz_zone', 'SELECT count(*) FROM cal WHERE date_trunc(''day'', COALESCE(z1, z2), ''America/New_York'') = timestamptz ''infinity'''),
	('trunc_ts_groups', 'SELECT date_trunc(''month'', COALESCE(t1, t2)) m, count(*) FROM cal GROUP BY 1')
) c(tag, q)
ORDER BY c.tag;

-- r9_vexpr_strmatch_err_tail and r9_vexpr_substr_multibyte
CREATE TABLE words (id int, w text) WITH (autovacuum_enabled = false);
INSERT INTO words SELECT i, CASE WHEN i = 150 THEN 'abz' WHEN i % 9 = 0 THEN NULL ELSE 'çaño_' || repeat('ü', i % 7) || 'é' || i END FROM generate_series(1, 300) i;
CREATE INDEX words_col ON words USING sift_col (id, w);
VACUUM (FREEZE, ANALYZE) words;
SELECT c.tag, runs_in_scan(c.q) AS pushed, same(c.q) AS same, outcome(c.q, true) LIKE '22025 %' AS raises
FROM (VALUES
	('like_escape_tail', 'SELECT id FROM words WHERE w LIKE ''ab\'' ORDER BY id LIMIT 5'),
	('like_escape_or', 'SELECT id FROM words WHERE id < 100 OR w LIKE ''ab\'' ORDER BY id LIMIT 5'),
	('like_escape_late', 'SELECT id FROM words WHERE w NOT LIKE ''ab\'' ORDER BY id LIMIT 300')
) c(tag, q)
ORDER BY c.tag;
SELECT c.tag, runs_in_scan(c.q) AS pushed, same(c.q) AS same, outcome(c.q, false) <> 'no rows' AS nonempty
FROM (VALUES
	('substr_mid', 'SELECT id FROM words WHERE substr(w, 3, 4) = ''ño_ü'' ORDER BY id LIMIT 300'),
	('substr_tail', 'SELECT id FROM words WHERE substr(w, 7) LIKE ''%é1%'' ORDER BY id LIMIT 300'),
	('substr_past_end', 'SELECT id FROM words WHERE substr(w, 12, 40) <> '''' ORDER BY id LIMIT 300'),
	('substr_before_start', 'SELECT id FROM words WHERE substr(w, -2, 5) = ''ça'' ORDER BY id LIMIT 300'),
	('concat_columns', 'SELECT id FROM words WHERE w || w LIKE ''%é1%ça%'' ORDER BY id LIMIT 300'),
	('concat_constant', 'SELECT id FROM words WHERE w || ''_a_tail_over_12_bytes'' LIKE ''%1_a_tail_over_12_bytes'' ORDER BY id LIMIT 300'),
	('concat_empty', 'SELECT id FROM words WHERE w || '''' = w ORDER BY id LIMIT 300'),
	('lower_of_concat', 'SELECT id FROM words WHERE lower(w || ''_UPPER_TAIL'') LIKE ''%1_upper_tail'' ORDER BY id LIMIT 300'),
	('upper_multibyte', 'SELECT id FROM words WHERE upper(w) LIKE ''%O_%'' ORDER BY id LIMIT 300')
) c(tag, q)
ORDER BY c.tag;

-- r9_unnest_null_strview
CREATE TABLE events (entity_id int NOT NULL, id int NOT NULL, payload jsonb) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i / 64, i,
	jsonb_build_object('parts', jsonb_build_array(
		CASE WHEN i % 4 = 0 THEN jsonb_build_object('score', 'x') ELSE jsonb_build_object('kind', 'kind_longer_than_12_bytes_' || (i % 37), 'score', 's' || (i % 3)) END,
		jsonb_build_object('kind', CASE WHEN i % 5 = 0 THEN NULL ELSE 'k' || i END)))
FROM generate_series(1, 4000) i;
CREATE INDEX events_col ON events USING sift_col (entity_id, id, payload) WITH (paths = 'payload.parts[]{kind text, score astext}');
VACUUM (FREEZE, ANALYZE) events;
SELECT c.tag, runs_in_scan(c.q) AS pushed, same(c.q) AS same, outcome(c.q, false) <> 'no rows' AS nonempty
FROM (VALUES
	('eq_long', 'SELECT entity_id, count(*) FROM events WHERE jsonb_path_exists(payload, ''$.parts[*] ? (@.kind == "kind_longer_than_12_bytes_5")'') GROUP BY entity_id'),
	('ne_long', 'SELECT entity_id, count(*) FROM events WHERE jsonb_path_exists(payload, ''$.parts[*] ? (@.kind != "kind_longer_than_12_bytes_5")'') GROUP BY entity_id'),
	('eq_short', 'SELECT entity_id, count(*) FROM events WHERE jsonb_path_exists(payload, ''$.parts[*] ? (@.kind == "k17")'') GROUP BY entity_id'),
	('eq_and_score', 'SELECT count(*) FROM events WHERE payload @? ''$.parts[*] ? (@.kind == "kind_longer_than_12_bytes_7" && @.score == "s1")''')
) c(tag, q)
ORDER BY c.tag;

DROP TABLE docs, jsonb_alias, cal, words, events;
DROP FUNCTION same(text), outcome(text,boolean), runs_in_scan(text), runq(text,boolean), pushed(text);
RESET r9.doc;
