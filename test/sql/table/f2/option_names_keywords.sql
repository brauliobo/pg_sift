-- The options of a sift_table name columns by their syntax (src/col/names_text.c, shared with sift_col): a column called like a codec, a skipping index kind, a sketch or a
-- clause of preagg is renamed where the option names it as a column and nowhere else, and a column named only as a codec or as the key of a path (doc.price) can be dropped.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE TABLE kw_events (id int, zstd int, lz4 int, bloom int, kll int, cube int, price int, amount int, doc jsonb) USING sift_table;
SELECT sift.table_set_option('kw_events'::regclass, 'compression', 'amount=zstd; zstd=lz4');
SELECT sift.table_set_option('kw_events'::regclass, 'skip_index', 'bloom: bloom');
SELECT sift.table_set_option('kw_events'::regclass, 'sketches', 'kll(kll)');
SELECT sift.table_set_option('kw_events'::regclass, 'preagg', 'cube(cube: amount)');
SELECT sift.table_set_option('kw_events'::regclass, 'paths', 'doc.price int4, doc.zstd int4');
INSERT INTO kw_events SELECT i, i, i, i, i, i % 3, i, i, jsonb_build_object('price', i, 'zstd', i) FROM generate_series(1, 1000) i;

ALTER TABLE kw_events RENAME COLUMN zstd TO z1;
ALTER TABLE kw_events RENAME COLUMN bloom TO b1;
ALTER TABLE kw_events RENAME COLUMN kll TO k1;
ALTER TABLE kw_events RENAME COLUMN cube TO c1;
SELECT name, value FROM sift.table_option_values WHERE rel = 'kw_events'::regclass ORDER BY name;

-- lz4 is only a codec of the option, price only a key of doc: both go; amount is a measure of preagg and stays
ALTER TABLE kw_events DROP COLUMN lz4;
ALTER TABLE kw_events DROP COLUMN price;
ALTER TABLE kw_events DROP COLUMN amount;
SELECT count(*), sum(z1), sum(c1), sum((doc->>'price')::int) FROM kw_events;

DROP TABLE kw_events;
