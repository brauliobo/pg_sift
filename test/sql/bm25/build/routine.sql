-- What the handler of the text index tells PostgreSQL, and the callbacks no other test reaches: the init fork of an unlogged index and the names of the build phases
CREATE EXTENSION pg_sift;
SELECT p, pg_indexam_has_property(a.oid, p) FROM pg_am a, unnest(ARRAY['can_order', 'can_unique', 'can_multi_col', 'can_exclude', 'can_include']) WITH ORDINALITY AS u(p, n)
	WHERE amname = 'sift' ORDER BY n;
SELECT n, pg_indexam_progress_phasename(a.oid, n) FROM pg_am a, generate_series(0, 7) n WHERE amname = 'sift' ORDER BY n;
SELECT opcname, amvalidate(o.oid) FROM pg_opclass o JOIN pg_am a ON a.oid = opcmethod WHERE amname = 'sift' ORDER BY opcname;

CREATE UNLOGGED TABLE items (id int, body text);
INSERT INTO items SELECT i, 'word' || i % 10 || ' common' FROM generate_series(1, 1000) i;
CREATE INDEX items_body ON items USING sift (body);
SELECT pg_relation_size('items_body', 'init') > 0 AS has_init_fork;
SET enable_seqscan = off;
SELECT count(*) FROM items WHERE body @@> 'word3';
INSERT INTO items VALUES (1001, 'word3 later');
SELECT count(*) FROM items WHERE body @@> 'word3';
DELETE FROM items WHERE id <= 500;
VACUUM items;
SELECT count(*) FROM items WHERE body @@> 'word3';
CREATE INDEX items_bad ON items USING sift (body) WITH (prefix_index = 16);
-- the inner scan starts again for each outer row
SELECT o.w, count(*) FROM (VALUES ('word3'), ('word4'), ('later')) o(w), LATERAL (SELECT id FROM items WHERE body @@> o.w) i GROUP BY o.w ORDER BY o.w;

DROP TABLE items;
DROP EXTENSION pg_sift;
