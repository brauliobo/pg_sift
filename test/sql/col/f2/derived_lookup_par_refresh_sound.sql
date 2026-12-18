-- A parallel refresh of a two-hop list_lookup sift_preagg after edits of both lookup hops and of the facts leaves the index sift.check-clean,
-- answering like the plain aggregate, and swept for the life of the shared memory of this server, so that a crash restart, which keeps the start of
-- the postmaster, still sweeps what a refresh cut short there left allocated (test/t/col/f2/derived_lookup_par_abort.sh).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

CREATE FUNCTION _swept_current(regclass) RETURNS bool
	AS 'pg_sift', 'sift_test_f2_swept_current' LANGUAGE C STRICT;

CREATE TABLE lps_ent (id int PRIMARY KEY, grp text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO lps_ent SELECT i, 'g' || (i % 40) FROM generate_series(1, 400) i;
CREATE TABLE lps_rul (id int PRIMARY KEY, grp text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text)
	WITH (autovacuum_enabled = false);
INSERT INTO lps_rul SELECT g * 1000 + t * 30 + c, 'g' || g, 't' || t, 'c' || c, 'la' || ((g + t) % 8), 'lb' || (c % 12)
FROM generate_series(0, 39) g, generate_series(0, 15) t, generate_series(0, 23) c;
CREATE INDEX lps_rul_key ON lps_rul (grp, tag, code);
CREATE TABLE lps_facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO lps_facts
SELECT i, 1 + i % 400, date '2020-01-01' + (i % 1400),
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 24), 'flag', 'x', 'val', i % 9),
         jsonb_build_object('tag', 't' || ((i + 3) % 16), 'code', 'c' || ((i + 7) % 24), 'flag', 'y', 'val', i % 5)))
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) lps_ent, lps_rul, lps_facts;

CREATE INDEX lps_ent_log ON lps_ent USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX lps_rul_log ON lps_rul USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX lps_facts_col ON lps_facts USING sift_col (id, entity_id, event_date, doc)
	WITH (key_order = 'entity_id,event_date', time_slice = '3 months',
	      paths = 'doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');
CREATE INDEX lps_pa ON lps_facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
	WITH (base = 'lps_facts_col', unnest = 'doc.items', dims = 'label, band', measures = 'avg(val), count(val), per_fact',
	      element_enum = flag, list_lookup = 'entity_id -> lps_ent(id, grp) | lps_rul(grp, tag=tag, code=code) -> (label, band) where band <> ''lb0''',
	      granularity = part, refresh = 'manual');

CREATE FUNCTION lps_same() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 0;
	FOR i IN 0..1 LOOP
		PERFORM set_config('sift.enable_agg', CASE i WHEN 0 THEN 'on' ELSE 'off' END, true);
		SELECT md5(json_agg(t)::text) INTO b FROM (
			SELECT r.label, r.band, count(it.val) AS n, round(avg(it.val)::numeric, 6) AS avg_v
			FROM lps_facts f JOIN lps_ent e ON e.id = f.entity_id
			CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(tag text, code text, flag text, val float8)
			JOIN lps_rul r ON r.grp = e.grp AND r.tag = it.tag AND r.code = it.code AND r.band <> 'lb0'
			GROUP BY r.label, r.band ORDER BY r.label, r.band) t;
		IF i = 0 THEN a := b; END IF;
	END LOOP;
	RETURN a IS NOT NULL AND a = b;
END $$;

SELECT status FROM sift.maintain('lps_pa');
UPDATE lps_rul SET label = 'edited' WHERE id % 7 = 1;
UPDATE lps_ent SET grp = 'g' || ((id + 1) % 40) WHERE id % 11 = 1;
UPDATE lps_facts SET doc = jsonb_set(doc, '{items,0,val}', '4') WHERE id % 13 = 1;
SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
SELECT status FROM sift.maintain('lps_pa');
SELECT current_setting('sift.test_par_workers')::int > 0 AS parallel_refresh;
RESET max_parallel_maintenance_workers;
SELECT count(*) AS check_rows FROM sift.check('lps_pa');
SELECT _swept_current('lps_pa') AS swept_this_life;
SELECT lps_same() AS parity;

DROP FUNCTION lps_same(), _swept_current(regclass);
DROP TABLE lps_facts, lps_rul, lps_ent CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
