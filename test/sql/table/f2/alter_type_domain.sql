-- A change between a domain and its base type that PostgreSQL makes without a rewrite keeps the cells of the parts: one that changes how a part keeps the values (bare bytes against the
-- datum image, a double against the integer of its bits) is refused, a USING expression that computes the value rewrites the rows, and one that keeps the form (a number, a domain of a number) is let through.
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
-- (a) a domain with a constraint: PostgreSQL rewrites the rows to check it; (b) a domain of varchar to text, another base type that PostgreSQL relabels: refused; (c) a numeric(10,2) to a domain
-- of it: its scaled integers read as numerics, the other way is refused; (d) a float to a domain of it, which parts keep as an integer of its bits, and back: refused
CREATE DOMAIN atd_txt_chk AS text CHECK (length(VALUE) < 100);
CREATE DOMAIN atd_vc AS varchar;
CREATE DOMAIN atd_f4 AS float4;
CREATE DOMAIN atd_f8 AS float8;
CREATE TABLE atd2 (id int, body text, vc atd_vc, n numeric(10,2), dn atd_num, f4 float4, f8 float8, df4 atd_f4, df8 atd_f8) USING sift_table;
INSERT INTO atd2 SELECT g, 'body' || g, 'vc' || g, g + 0.25, g + 0.75, g + 0.5, g + 0.125, g + 0.5, g + 0.125 FROM generate_series(1, 3) g;
ALTER TABLE atd2 ALTER COLUMN body TYPE atd_txt_chk;
ALTER TABLE atd2 ALTER COLUMN vc TYPE text;
ALTER TABLE atd2 ALTER COLUMN n TYPE atd_num;
ALTER TABLE atd2 ALTER COLUMN dn TYPE numeric(10,2);
ALTER TABLE atd2 ALTER COLUMN f4 TYPE atd_f4;
ALTER TABLE atd2 ALTER COLUMN f8 TYPE atd_f8;
ALTER TABLE atd2 ALTER COLUMN df4 TYPE float4;
ALTER TABLE atd2 ALTER COLUMN df8 TYPE float8;
ALTER TABLE atd2 ALTER COLUMN vc TYPE text USING vc || '';
ALTER TABLE atd2 ALTER COLUMN f4 TYPE atd_f4 USING f4 + 0;
ALTER TABLE atd2 ALTER COLUMN df8 TYPE float8 USING df8 + 0;
INSERT INTO atd2 VALUES (4, 'body4', 'vc4', 4.25, 4.75, 4.5, 4.125, 4.5, 4.125);
UPDATE atd2 SET n = n + 1, f4 = f4 + 1 WHERE id = 1;
SELECT id, body, vc, n, dn, f4, f8, df4, df8 FROM atd2 ORDER BY id;
SELECT sum(n) AS n_sum, sum(f4) AS f4_sum, sum(df8) AS df8_sum FROM atd2;
VACUUM atd2;
SELECT id, body, vc, n, f4, df8 FROM atd2 ORDER BY id;
SELECT count(*) AS damaged FROM sift.check('atd2'::regclass);
SELECT pg_typeof(body) AS body_type, pg_typeof(vc) AS vc_type, pg_typeof(n) AS n_type, pg_typeof(f4) AS f4_type FROM atd2 LIMIT 1;
DROP TABLE atd2;
DROP DOMAIN atd_txt_chk;
DROP DOMAIN atd_vc;
DROP DOMAIN atd_f4;
DROP DOMAIN atd_f8;
DROP DOMAIN atd_txt;
DROP DOMAIN atd_num;
DROP DOMAIN atd_int;
