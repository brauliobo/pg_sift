-- A change between a domain and its base type that PostgreSQL makes without a rewrite keeps the cells of the parts: one that changes how a part keeps the strings (bare bytes against the
-- datum image) is refused, a USING expression that computes the value rewrites the rows, and one that keeps the form (a number, a domain of a number) is let through.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\set VERBOSITY default
CREATE DOMAIN atd_txt AS text;
CREATE DOMAIN atd_num AS numeric(10,2);
CREATE DOMAIN atd_int AS int;
CREATE TABLE atd (id int, label atd_txt, body text, value_num atd_num, counter_a atd_int) USING sift_table;
INSERT INTO atd SELECT g, 'label' || g, 'body' || g, g + 0.25, g * 10 FROM generate_series(1, 3) g;
-- the domain of a string and its base type: refused both ways
ALTER TABLE atd ALTER COLUMN label TYPE text;
ALTER TABLE atd ALTER COLUMN body TYPE atd_txt;
ALTER TABLE atd ALTER COLUMN label TYPE text USING label::text;
-- a USING expression that computes the value rewrites the rows
ALTER TABLE atd ALTER COLUMN label TYPE text USING label || '';
ALTER TABLE atd ALTER COLUMN body TYPE atd_txt USING body || '';
-- the same form either way: no rewrite needed
ALTER TABLE atd ALTER COLUMN counter_a TYPE int;
ALTER TABLE atd ALTER COLUMN value_num TYPE numeric;
SELECT id, label, length(label) AS label_len, body, length(body) AS body_len, value_num, counter_a FROM atd ORDER BY id;
SELECT pg_typeof(label) AS label_type, pg_typeof(body) AS body_type FROM atd LIMIT 1;
DROP TABLE atd;
DROP DOMAIN atd_txt;
DROP DOMAIN atd_num;
DROP DOMAIN atd_int;
