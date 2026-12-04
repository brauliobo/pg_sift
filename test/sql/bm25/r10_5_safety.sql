-- A BM25 index of a temporary table built again in its truncated file with rows of the same shape (ON COMMIT DELETE ROWS, a TRUNCATE in the transaction that
-- made the table): its segments come back with the same generations and the same lengths, and every query answers the rows the file holds now, never the
-- bytes the backend kept of the earlier contents. A cursor that read the old contents is closed before the file is emptied.
SET client_min_messages = warning;
\set VERBOSITY terse
SET enable_seqscan = off;

CREATE TEMP TABLE r_d (id int, v text) ON COMMIT DELETE ROWS;
CREATE INDEX r_d_ix ON r_d USING sift (v) WITH (write_buffer_limit = 128);
BEGIN;
INSERT INTO r_d SELECT g, 'apple w' || g FROM generate_series(1, 20000) g;
SELECT count(*) > 1 AS segments FROM sift.segments('r_d_ix') WHERE kind = 'immutable';
DECLARE c CURSOR FOR SELECT id FROM r_d WHERE v @@> 'apple' ORDER BY id;
FETCH 3 FROM c;
SELECT count(*) FROM r_d WHERE v @@> 'apple';
FETCH 2 FROM c;
CLOSE c;
COMMIT;
-- the same words, lengths and documents under another word
BEGIN;
INSERT INTO r_d SELECT g, 'grape w' || g FROM generate_series(1, 20000) g;
SELECT count(*) FROM r_d WHERE v @@> 'grape';
SELECT count(*) FROM r_d WHERE v @@> 'apple';
SELECT id FROM r_d WHERE v @@> 'grape AND w7' ORDER BY sift.score(ctid) DESC LIMIT 1;
COMMIT;

BEGIN;
CREATE TEMP TABLE r_n (id int, v text) ON COMMIT DROP;
INSERT INTO r_n SELECT g, 'lemon w' || g FROM generate_series(1, 20000) g;
CREATE INDEX r_n_ix ON r_n USING sift (v) WITH (write_buffer_limit = 128);
SELECT count(*) FROM r_n WHERE v @@> 'lemon';
TRUNCATE r_n;
INSERT INTO r_n SELECT g, 'melon w' || g FROM generate_series(1, 20000) g;
SELECT count(*) > 1 AS segments FROM sift.segments('r_n_ix') WHERE kind = 'immutable';
SELECT count(*) FROM r_n WHERE v @@> 'melon';
SELECT count(*) FROM r_n WHERE v @@> 'lemon';
SELECT count(*) FROM r_n WHERE v @@> 'w2*';
COMMIT;
DROP TABLE r_d;
