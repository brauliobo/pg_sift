\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET statement_timeout = '2s';
CREATE EXTENSION pg_sift;
CREATE TABLE docs (id int, body text);
CREATE TABLE facts (LIKE docs);
CREATE UNIQUE INDEX docs_search ON docs USING sift (body);
CREATE UNIQUE INDEX facts_body ON facts (body);
INSERT INTO docs SELECT i, 'alpha' || i % 2400 FROM generate_series(1, 2600) i ON CONFLICT DO NOTHING;
INSERT INTO facts SELECT i, 'alpha' || i % 2400 FROM generate_series(1, 2600) i ON CONFLICT DO NOTHING;
SELECT count(*) > 1 AND max(bytes) <= 17 * current_setting('block_size')::int AS bounded
FROM sift.segments('docs_search');
SELECT sift.promote('docs_search') >= 0 AS promoted;
DELETE FROM docs WHERE id % 5 = 0;
DELETE FROM facts WHERE id % 5 = 0;
INSERT INTO docs SELECT i, 'alpha' || i % 2600 FROM generate_series(2601, 5400) i ON CONFLICT DO NOTHING;
INSERT INTO facts SELECT i, 'alpha' || i % 2600 FROM generate_series(2601, 5400) i ON CONFLICT DO NOTHING;
SELECT NOT EXISTS (TABLE docs EXCEPT ALL TABLE facts) AND NOT EXISTS (TABLE facts EXCEPT ALL TABLE docs) AS matching;
DROP TABLE docs, facts;
DROP EXTENSION pg_sift;
