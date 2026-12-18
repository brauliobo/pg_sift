-- A list-lookup sift_preagg (two-hop lookup) whose part is damaged under a two-level unnest aggregate: the statement that reads the damage fails once and takes the index out of
-- service; from then on every plan, fresh or prepared before the damage, answers without it and as the heap does. REINDEX puts it back.
\set ECHO none
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.on_corruption = quarantine;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
\set VERBOSITY terse

CREATE TABLE owners (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO owners SELECT i, 'k' || (i % 3) FROM generate_series(1, 24) i;
CREATE INDEX owners_col ON owners USING sift_col (id, kind) WITH (track_changes = id);
CREATE TABLE rules (id int PRIMARY KEY, kind text NOT NULL, tag text NOT NULL, code text NOT NULL, label text);
INSERT INTO rules SELECT i, 'k' || (i % 3), 't' || ((i / 3) % 4), 'c' || ((i / 12) % 4), 'lbl' || (i % 5) FROM generate_series(0, 47) i;
CREATE UNIQUE INDEX rules_key ON rules (kind, tag, code);
CREATE INDEX rules_col ON rules USING sift_col (id) WITH (track_changes = id);
CREATE TABLE items (id bigint PRIMARY KEY, owner int NOT NULL, day date NOT NULL, doc jsonb NOT NULL);
INSERT INTO items SELECT i, 1 + i % 24, date '2025-01-01' + i % 60,
	jsonb_build_object('lines', jsonb_build_array(
		jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || ((i + 1) % 4), 'val', (i % 10)::float8),
		jsonb_build_object('tag', 't' || ((i + 2) % 4), 'code', 'c' || ((i + 3) % 4), 'val', ((i + 4) % 10)::float8)))
FROM generate_series(1, 2000) i;
CREATE INDEX items_col ON items USING sift_col (id, owner, day, doc)
	WITH (key_order = 'owner, day', paths = 'doc.fixed astext, doc.lines[]{tag astext, code astext, val float8}', preagg = 'off');
CREATE INDEX items_label ON items USING sift_preagg (owner, date_trunc('month'::text, day::timestamp))
	WITH (base = items_col, unnest = 'doc.lines', dims = label, measures = 'avg(val), count(val), per_fact', granularity = part,
		list_lookup = 'owner -> owners(id, kind) | rules(kind, tag=tag, code=code) -> (label) where label IS NOT NULL bypass doc.fixed');
VACUUM (ANALYZE) owners, rules, items;

\set q 'WITH x AS NOT MATERIALIZED (SELECT f.id, f.owner, CASE WHEN jsonb_exists(f.doc, ''fixed'') THEN l.tag ELSE r.label END AS label, l.val FROM items f JOIN owners o ON o.id = f.owner CROSS JOIN LATERAL jsonb_to_recordset(f.doc[''lines'']) AS l(tag text, code text, val float8) LEFT JOIN LATERAL (SELECT m.label FROM rules m WHERE m.label IS NOT NULL AND m.kind = o.kind AND m.tag = l.tag AND m.code = l.code AND NOT jsonb_exists(f.doc, ''fixed'') LIMIT 1) r ON true WHERE l.val IS NOT NULL), c AS (SELECT id, owner, label, avg(val) AS v, count(id) AS n FROM x WHERE label IS NOT NULL GROUP BY 1, 2, 3) SELECT label, round(avg(v)::numeric, 6) AS v, sum(n) AS n, count(DISTINCT id) AS ids FROM c GROUP BY 1'
SELECT set_config('lookup.q', :'q', false) \g /dev/null

CREATE FUNCTION pg_temp.answer(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ DECLARE r text; BEGIN EXECUTE 'CREATE TEMP TABLE answer_rows AS ' || stmt; SELECT string_agg(a::text, ';' ORDER BY a::text) INTO r FROM answer_rows a;
DROP TABLE answer_rows; RETURN r; END $$;
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN PERFORM pg_temp.answer(stmt); RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;
CREATE FUNCTION pg_temp.reads_preagg(stmt text) RETURNS bool LANGUAGE plpgsql AS
$$ DECLARE j jsonb; BEGIN EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF, SUMMARY OFF) ' || stmt INTO j;
RETURN jsonb_path_exists(j, '$.** ? (exists(@."Pre-Aggregated Granules") || exists(@."Stored Preaggregate Arms"))'); END $$;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SELECT pg_temp.answer(current_setting('lookup.q')) AS heap \gset
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT 'in_service', pg_temp.answer(current_setting('lookup.q')) = :'heap' AS same, pg_temp.reads_preagg(current_setting('lookup.q')) AS reads_preagg;
SET plan_cache_mode = force_generic_plan;
PREPARE before_damage AS :q;
SELECT 'prepared_in_service', pg_temp.answer('EXECUTE before_damage') = :'heap' AS same;

-- a section of the first data page of the part, with the page checksum made again: only the section checksum, read when the part is aggregated, sees it
SELECT sift._test_f2_poke_sealed('items_label', b, 226, 255, 1) FROM generate_series(1, pg_relation_size('items_label') / 8192 - 1) b
WHERE (sift._test_page('items_label', b)).type = 34 ORDER BY b LIMIT 1 \g /dev/null

SELECT 'detecting_statement', pg_temp.state_of(current_setting('lookup.q'));
SELECT 'quarantined', index::text, error_code, detections FROM sift.quarantine;
SELECT 'fresh_plan', pg_temp.answer(current_setting('lookup.q')) = :'heap' AS same, pg_temp.reads_preagg(current_setting('lookup.q')) AS reads_preagg;
SELECT 'prepared_plan', pg_temp.state_of('EXECUTE before_damage'), pg_temp.answer('EXECUTE before_damage') = :'heap' AS same,
	pg_temp.reads_preagg('EXECUTE before_damage') AS reads_preagg;
SELECT 'refused_scans', refused_scans FROM sift.quarantine;
CREATE FUNCTION pg_temp.plan_names(stmt text, ix text) RETURNS bool LANGUAGE plpgsql AS
$$ DECLARE l text; BEGIN IF current_setting('server_version_num')::int < 180000 THEN RETURN false; END IF; FOR l IN EXECUTE 'EXPLAIN (COSTS OFF, SIFT) ' || stmt LOOP IF strpos(l, ix) > 0 THEN RETURN true; END IF; END LOOP; RETURN false; END $$;
SELECT 'explain_sift', pg_temp.plan_names(current_setting('lookup.q'), 'items_label') AS names_index;

REINDEX INDEX items_label;
SELECT 'reindexed', (SELECT count(*) FROM sift.quarantine) AS quarantined, pg_temp.answer(current_setting('lookup.q')) = :'heap' AS same,
	pg_temp.reads_preagg(current_setting('lookup.q')) AS reads_preagg;
DEALLOCATE before_damage;

DROP TABLE items, rules, owners;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
