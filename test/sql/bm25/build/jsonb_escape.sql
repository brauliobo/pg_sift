-- CREATE INDEX on jsonb writes each string as escape_json does, a slice of the string at a time: a control
-- character takes 6 bytes (\u0001), so a slice of them grows six times. Strings of 500 (a document read
-- whole), 510, 600 and 5000 control characters and mixed text index the terms of their text form.
CREATE EXTENSION pg_sift_test;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE docs (id int, doc jsonb);
INSERT INTO docs VALUES
	(1, jsonb_build_object('k', repeat(chr(1), 510))),
	(2, jsonb_build_object('k', repeat(chr(1), 600))),
	(3, jsonb_build_object('k', repeat(chr(1), 5000))),
	(4, jsonb_build_object('k', repeat(chr(31), 500) || ' resident')),
	(5, jsonb_build_object(repeat(chr(2), 700) || 'key', 'alpha' || repeat(chr(1) || 'beta' || chr(10) || '"q\' || chr(9), 300) || 'gamma')),
	(6, jsonb_build_array(repeat(chr(8) || chr(12) || chr(13) || 'delta', 400), 'plain epsilon'));
CREATE TABLE docs_text AS SELECT id, doc::text AS doc FROM docs;

CREATE INDEX docs_idx ON docs USING sift (doc);
CREATE INDEX docs_text_idx ON docs_text USING sift (doc);

CREATE FUNCTION postings(idx regclass, rel regclass) RETURNS TABLE (id int, term text, tf int, dl int) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE format('SELECT d.id, p.term, p.tf::int, p.dl::int FROM sift._test_postings($1) p JOIN %s d ON d.ctid = p.tid', rel)
		USING idx;
END $$;

SELECT count(*) AS postings, count(DISTINCT id) AS docs FROM postings('docs_idx', 'docs');
(SELECT * FROM postings('docs_idx', 'docs') EXCEPT ALL SELECT * FROM postings('docs_text_idx', 'docs_text'))
UNION ALL
(SELECT * FROM postings('docs_text_idx', 'docs_text') EXCEPT ALL SELECT * FROM postings('docs_idx', 'docs'));
SELECT id FROM docs WHERE doc @@> 'u0001' ORDER BY id;
SELECT id FROM docs WHERE doc @@> 'u0001beta AND tgamma OR u0002key OR epsilon OR resident' ORDER BY id;
SELECT count(*) FROM sift.check('docs_idx', true);

DROP TABLE docs, docs_text;
DROP FUNCTION postings(regclass, regclass);
DROP EXTENSION pg_sift_test;
