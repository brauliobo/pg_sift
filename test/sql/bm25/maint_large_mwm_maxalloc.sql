-- Regression test for BM25 sift.maintain() and sift.merge() under large
-- maintenance_work_mem (4GB / 8GB): docset_init must not pass > MaxAllocSize
-- (1 GiB - 1) to MemoryContextAlloc when reserving a merge doc cache.

CREATE FUNCTION docs_sections(title text, city text) RETURNS text LANGUAGE sql IMMUTABLE AS
	$$ SELECT coalesce(title, '') || chr(29) || coalesce(city, '') $$;

CREATE TABLE docs (id int PRIMARY KEY, title text, city text);
CREATE TABLE docs_ref (id int PRIMARY KEY, title text, city text);

INSERT INTO docs_ref
SELECT g,
	'harbor ' || (ARRAY['alpha', 'aurora', 'beacon', 'cobalt', 'harbor', 'meadow', 'summit', 'timber'])[1 + (g % 8)] ||
	' note' || (g % 19),
	(ARRAY['austin', 'boston', 'denver', 'lisbon', 'madrid', 'osaka', 'prague', 'vienna'])[1 + ((g * 3) % 8)]
FROM generate_series(1, 600) g;

INSERT INTO docs SELECT * FROM docs_ref WHERE id <= 150;

CREATE INDEX docs_ref_idx ON docs_ref USING sift (docs_sections(title, city)) WITH (fields = 'title,city', prefix_index = '15');
CREATE INDEX docs_idx ON docs USING sift (docs_sections(title, city)) WITH (fields = 'title,city', prefix_index = '15');

-- Build multiple immutable segments so maintain() and merge() must merge segments.
DO $$
BEGIN
	FOR b IN 0..2 LOOP
		INSERT INTO docs SELECT * FROM docs_ref WHERE id > 150 + b * 100 AND id <= 250 + b * 100;
		PERFORM sift.promote('docs_idx');
	END LOOP;
END $$;

-- 4GB: maintenance_work_mem / 4 == 1073741824 == MaxAllocSize + 1.
SET maintenance_work_mem = '4GB';
SET max_parallel_maintenance_workers = 0;
SELECT NOT busy AS maintained_4gb FROM sift.maintain('docs_idx');
SELECT sift.merge('docs_idx', true) >= 0 AS merged_4gb;

-- Insert more batches and exercise 8GB as well.
DO $$
BEGIN
	FOR b IN 0..2 LOOP
		INSERT INTO docs SELECT * FROM docs_ref WHERE id > 450 + b * 50 AND id <= 500 + b * 50;
		PERFORM sift.promote('docs_idx');
	END LOOP;
END $$;

SET maintenance_work_mem = '8GB';
SELECT NOT busy AS maintained_8gb FROM sift.maintain('docs_idx');
SELECT sift.merge('docs_idx', true) >= 0 AS merged_8gb;

RESET max_parallel_maintenance_workers;
RESET maintenance_work_mem;

SELECT count(*) AS immutable_segs, sum(ndocs) AS indexed_docs
FROM sift.segments('docs_idx')
WHERE kind = 'immutable';

-- Exact query parity against the freshly built reference index.
CREATE FUNCTION docs_top(tbl regclass, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	r text;
BEGIN
	EXECUTE format(
		'SELECT string_agg(id || '':'' || round(s::numeric, 3), '','' ORDER BY s DESC, id) '
		'FROM (SELECT id, sift.score(ctid) s FROM %s WHERE docs_sections(title, city) @@> %L ORDER BY sift.score(ctid) DESC, id LIMIT 10) x',
		tbl, q
	) INTO r;
	RETURN r;
END $$;

CREATE TABLE docs_qs (q text);
INSERT INTO docs_qs VALUES
	('harbor'),
	('title:aurora'),
	('city:lisbon'),
	('title:beacon AND city:osaka'),
	('title:sum*'),
	('city:vie*'),
	('"harbor cobalt"');

SELECT q,
	docs_top('docs', q) IS NOT DISTINCT FROM docs_top('docs_ref', q) AS same_top,
	(SELECT count(*) FROM docs WHERE docs_sections(title, city) @@> q) =
	(SELECT count(*) FROM docs_ref WHERE docs_sections(title, city) @@> q) AS same_count
FROM docs_qs
ORDER BY q;

SELECT sift.verify('docs_idx', true) IS NOT NULL AS verified;

DROP TABLE docs, docs_ref, docs_qs;
DROP FUNCTION docs_top(regclass, text);
DROP FUNCTION docs_sections(text, text);
