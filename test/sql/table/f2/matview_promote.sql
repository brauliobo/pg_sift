-- sift.promote and sift.merge take a materialized view stored as a sift_table of Format 2.0 as they take a table: one maintenance step (they refused it as not a sift relation).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE TABLE mp_src (id int, grp int);
INSERT INTO mp_src SELECT i, i % 7 FROM generate_series(1, 5000) i;
CREATE MATERIALIZED VIEW mp_view USING sift_table AS SELECT id, grp FROM mp_src;
SELECT am, format_major FROM sift.status('mp_view');
SELECT sift.promote('mp_view') >= 0 AS promoted, sift.merge('mp_view') >= 0 AS merged, sift.merge('mp_view', true) >= 0 AS forced;
REFRESH MATERIALIZED VIEW mp_view;
SELECT sift.promote('mp_view') >= 0 AS promoted_after_refresh;
SELECT count(*), sum(grp) FROM mp_view;

DROP MATERIALIZED VIEW mp_view;
DROP TABLE mp_src;
