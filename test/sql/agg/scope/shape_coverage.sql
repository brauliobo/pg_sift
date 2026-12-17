-- Scope shape coverage and ring-miss fallback:
--   1. Older-window Top-N ring misses choose Sift Ordered Scan directly instead of falling back through Sift Scope Summary -> Join,
--      while recent and unbounded Top-N queries keep Stored Top-N.
--   2. Equivalent materialized unique-key CTEs and complete literal member lists use Stored summary after proving live membership,
--      while strict subsets, missing dimension rows, dirty uncommitted edits, empty/disjoint filters, and RLS stay exact.
--   3. Indirect two-path UNION arms written with nested IN match the same stored summary / Stored Top-N paths as JOIN arms,
--      before edits, during pending pair edits, and after maintenance, while narrow/retired/single-arm controls stay exact.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';

CREATE TABLE sc_items (unit int PRIMARY KEY, area int NOT NULL);
INSERT INTO sc_items SELECT i, i % 5 FROM generate_series(1, 128) i;

CREATE TABLE sc_groups (unit int NOT NULL, band int NOT NULL, retired date);
CREATE UNIQUE INDEX sc_groups_live ON sc_groups (band, unit) WHERE retired IS NULL;
INSERT INTO sc_groups SELECT i, 1, NULL FROM generate_series(1, 64) i;
INSERT INTO sc_groups SELECT i, 2, NULL FROM generate_series(49, 96) i;
INSERT INTO sc_groups VALUES (97, 1, DATE '2010-01-01');

CREATE TABLE sc_grants (unit int, band int, owner int NOT NULL, actor int NOT NULL, retired date);
CREATE INDEX sc_grants_unit ON sc_grants (unit, owner) WHERE retired IS NULL;
CREATE INDEX sc_grants_band ON sc_grants (band, owner) WHERE retired IS NULL;
INSERT INTO sc_grants VALUES
	(1, NULL, 9, 1, NULL), (1, NULL, 9, 2, NULL), (101, NULL, 9, 1, NULL),
	(NULL, 1, 9, 2, NULL), (NULL, 2, 9, 2, NULL), (102, NULL, 9, 1, DATE '2010-01-01'),
	(NULL, 1, 10, 1, NULL), (NULL, 2, 10, 1, DATE '2010-01-01'), (NULL, NULL, 9, 3, NULL);

CREATE TABLE sc_events (
	seq int PRIMARY KEY,
	unit int NOT NULL,
	stamp date NOT NULL,
	origin int NOT NULL,
	retired date
);
INSERT INTO sc_events
SELECT i, 1 + i % 128, DATE '2010-01-01' + ((i / 128) % 90), i % 3,
	CASE WHEN i % 31 = 0 THEN DATE '2011-01-02' END
FROM generate_series(0, 16383) i;

VACUUM (FREEZE, ANALYZE) sc_items, sc_groups, sc_grants, sc_events;

CREATE INDEX sc_groups_log ON sc_groups USING sift_col (unit, band) WITH (track_changes = 'ctid');
CREATE INDEX sc_grants_log ON sc_grants USING sift_col (unit, owner) WITH (track_changes = 'ctid');
CREATE INDEX sc_grants_sets ON sc_grants USING sift_col (band, owner) WITH (track_changes = 'ctid');
CREATE INDEX sc_events_col ON sc_events USING sift_col (seq, unit, stamp, origin, retired)
	WITH (key_order = 'unit,stamp', preagg = 'basic');
CREATE INDEX sc_events_band ON sc_events USING sift_scope (unit, stamp)
	WITH (base = 'sc_events_col', pairs = 'sc_groups(unit,band) using sc_groups_live', dims = 'origin')
	WHERE retired IS NULL;
CREATE INDEX sc_events_owner ON sc_events USING sift_scope (unit, stamp)
	WITH (base = 'sc_events_col',
		pairs = 'sc_grants(unit,owner) using sc_grants_unit | sc_grants(band,owner) using sc_grants_band via sc_groups(band,unit) using sc_groups_live',
		dims = 'origin')
	WHERE retired IS NULL;

CREATE FUNCTION pg_temp.check_query(label text, q text, ordered boolean DEFAULT false)
RETURNS TABLE(name text, exact boolean, provider text, source text) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n jsonb;
	got_rows text;
	want_rows text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || q INTO j;
	n := jsonb_path_query_first(j->0->'Plan', 'strict $.** ? (exists(@."Custom Plan Provider") && @."Actual Loops" > 0)');
	IF ordered THEN
		EXECUTE 'SELECT string_agg(r::text, '','') FROM (' || q || ') r' INTO got_rows;
	ELSE
		EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO got_rows;
	END IF;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	IF ordered THEN
		EXECUTE 'SELECT string_agg(r::text, '','') FROM (' || q || ') r' INTO want_rows;
	ELSE
		EXECUTE 'SELECT string_agg(r::text, '','' ORDER BY r::text) FROM (' || q || ') r' INTO want_rows;
	END IF;
	RETURN QUERY SELECT label, got_rows IS NOT DISTINCT FROM want_rows,
		coalesce(n->>'Custom Plan Provider', 'native'), coalesce(n->>'Scope Source', '-');
END $$;

-- 1. Older-window Top-N ring miss chooses Sift Ordered Scan directly; recent/nodate keep Stored Top-N
SELECT * FROM pg_temp.check_query('owner_page_old',
	$q$SELECT seq, stamp FROM sc_events WHERE retired IS NULL
	   AND unit IN (SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	                UNION SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9)
	   AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'
	   ORDER BY stamp DESC, seq DESC LIMIT 20$q$, true);

SELECT * FROM pg_temp.check_query('owner_page_recent',
	$q$SELECT seq, stamp FROM sc_events WHERE retired IS NULL
	   AND unit IN (SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	                UNION SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9)
	   AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-04-01'
	   ORDER BY stamp DESC, seq DESC LIMIT 20$q$, true);

SELECT * FROM pg_temp.check_query('owner_page_nodate',
	$q$SELECT seq, stamp FROM sc_events WHERE retired IS NULL
	   AND unit IN (SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	                UNION SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9)
	   ORDER BY stamp DESC, seq DESC LIMIT 20$q$, true);

-- 2. Equivalent materialized CTE and complete literal list use Stored summary; subsets and disjoint lists do not
SELECT string_agg(unit::text, ',' ORDER BY unit) AS band_ids FROM sc_groups WHERE retired IS NULL AND band = 1 \gset
SELECT string_agg(unit::text, ',' ORDER BY unit) AS owner_ids FROM (
	SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	UNION
	SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9
) s \gset

SELECT * FROM pg_temp.check_query('band_wide',
	$q$WITH d AS MATERIALIZED (SELECT * FROM sc_items WHERE unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1))
	   SELECT count(*) FROM sc_events JOIN d USING (unit) WHERE retired IS NULL AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'$q$);

SELECT * FROM pg_temp.check_query('owner_wide',
	$q$WITH d AS MATERIALIZED (SELECT * FROM sc_items WHERE unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9))
	   SELECT count(*) FROM sc_events JOIN d USING (unit) WHERE retired IS NULL AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'$q$);

SELECT * FROM pg_temp.check_query('band_segment',
	$q$WITH d AS MATERIALIZED (SELECT * FROM sc_items WHERE unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1) AND area = 1)
	   SELECT count(*) FROM sc_events JOIN d USING (unit) WHERE retired IS NULL AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'$q$);

SELECT * FROM pg_temp.check_query('band_redundant',
	'SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1) '
	|| 'AND stamp BETWEEN DATE ''2010-01-18'' AND DATE ''2010-03-12'' AND unit IN (' || :'band_ids' || ')');

SELECT * FROM pg_temp.check_query('owner_redundant',
	'SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN ('
	|| 'SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL UNION '
	|| 'SELECT m.unit FROM sc_grants a JOIN sc_groups m ON m.band = a.band AND m.retired IS NULL WHERE a.retired IS NULL AND owner = 9) '
	|| 'AND stamp BETWEEN DATE ''2010-01-18'' AND DATE ''2010-03-12'' AND unit IN (' || :'owner_ids' || ')');

SELECT * FROM pg_temp.check_query('band_subset',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1)
	   AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12' AND unit IN (1, 2, 3, 4)$q$);

SELECT * FROM pg_temp.check_query('band_empty',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1)
	   AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12' AND unit IN (110, 111)$q$);

-- 3. Negative safety controls: missing dimension row and dirty uncommitted member edit trigger fallback with exact parity
BEGIN;
DELETE FROM sc_items WHERE unit = 5;
SELECT * FROM pg_temp.check_query('band_wide_missing_item',
	$q$WITH d AS MATERIALIZED (SELECT * FROM sc_items WHERE unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1))
	   SELECT count(*) FROM sc_events JOIN d USING (unit) WHERE retired IS NULL AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'$q$);
ROLLBACK;

BEGIN;
INSERT INTO sc_groups VALUES (105, 1, NULL);
SELECT * FROM pg_temp.check_query('band_redundant_dirty_member',
	'SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1) '
	|| 'AND stamp BETWEEN DATE ''2010-01-18'' AND DATE ''2010-03-12'' AND unit IN (' || :'band_ids' || ')');
ROLLBACK;

-- 4. Role / RLS negative control: RLS on dimension table refuses summary shortcut and preserves exact parity
CREATE ROLE sc_rls_reader;
GRANT SELECT ON sc_items, sc_groups, sc_events TO sc_rls_reader;
ALTER TABLE sc_items ENABLE ROW LEVEL SECURITY;
CREATE POLICY sc_items_even ON sc_items FOR SELECT TO sc_rls_reader USING (unit % 2 = 0);
BEGIN;
SET LOCAL ROLE sc_rls_reader;
SELECT * FROM pg_temp.check_query('band_wide_rls',
	$q$WITH d AS MATERIALIZED (SELECT * FROM sc_items WHERE unit IN (SELECT unit FROM sc_groups WHERE retired IS NULL AND band = 1))
	   SELECT count(*) FROM sc_events JOIN d USING (unit) WHERE retired IS NULL AND stamp BETWEEN DATE '2010-01-18' AND DATE '2010-03-12'$q$);
ROLLBACK;
DROP POLICY sc_items_even ON sc_items;
ALTER TABLE sc_items DISABLE ROW LEVEL SECURITY;
REVOKE ALL ON sc_items, sc_groups, sc_events FROM sc_rls_reader;
DROP ROLE sc_rls_reader;

-- 5. Nested IN in indirect arm of direct UNION indirect: base, pending pair edit, and after maintain
SELECT * FROM pg_temp.check_query('nested_base_count',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))$q$);

SELECT * FROM pg_temp.check_query('nested_base_bucket',
	$q$SELECT origin, count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))
	   GROUP BY origin$q$);

SELECT * FROM pg_temp.check_query('nested_base_page',
	$q$SELECT seq, stamp FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))
	   ORDER BY stamp DESC, seq DESC LIMIT 20$q$, true);

SELECT * FROM pg_temp.check_query('nested_narrow_control',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND actor = 1 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND actor = 1 AND band IS NOT NULL))$q$);

SELECT * FROM pg_temp.check_query('nested_retired_control',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))$q$);

SELECT * FROM pg_temp.check_query('nested_empty_owner',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = -99 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = -99 AND band IS NOT NULL))$q$);

UPDATE sc_grants SET retired = DATE '2011-03-02' WHERE owner = 9 AND band = 1;

SELECT * FROM pg_temp.check_query('nested_pending_count',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))$q$);

SELECT busy FROM sift.maintain('sc_events_owner') \gset

SELECT * FROM pg_temp.check_query('nested_ready_count',
	$q$SELECT count(*) FROM sc_events WHERE retired IS NULL AND unit IN (
	       SELECT unit FROM sc_grants WHERE retired IS NULL AND owner = 9 AND unit IS NOT NULL
	       UNION SELECT unit FROM sc_groups WHERE retired IS NULL AND band IN (
	           SELECT band FROM sc_grants WHERE retired IS NULL AND owner = 9 AND band IS NOT NULL))$q$);

DROP TABLE sc_events, sc_grants, sc_groups, sc_items;
