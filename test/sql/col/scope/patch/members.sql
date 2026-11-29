-- A read of a key whose members got their pairs after the scope summary is the same for an integer, a text and a uuid member: the summary takes the members the journal names as the changes since
-- it (Summary Coverage: Corrected with changes). Each read is md5 equal through the scope node, through sift with sift.agg_scope off and through the normal plan.
CREATE EXTENSION pg_sift;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- 600 members of 100 facts, 40 keys of one or two members in three; the pairs of 75 members (one in eight) get the key 17 after the build
CREATE FUNCTION tables(typ text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	sqltype text := CASE typ WHEN 'int' THEN 'int' WHEN 'text' THEN 'text' ELSE 'uuid' END;
BEGIN
	EXECUTE format('CREATE TABLE pairs_%1$s (m %2$s NOT NULL, k int NOT NULL, PRIMARY KEY (m, k))', typ, sqltype);
	EXECUTE format('INSERT INTO pairs_%1$s SELECT %3$s, 1 + (m * 7 + j * 31) %% 40 FROM generate_series(1, 600) m, generate_series(0, 2) j WHERE j <= m %% 3 ON CONFLICT DO NOTHING',
		typ, sqltype, CASE typ WHEN 'int' THEN 'm' WHEN 'text' THEN '''member-'' || m' ELSE 'md5(m::text)::uuid' END);
	EXECUTE format('CREATE INDEX pairs_%1$s_journal ON pairs_%1$s USING sift_col (m, k) WITH (track_changes = ''ctid'')', typ);
	EXECUTE format('CREATE TABLE facts_%1$s (id int PRIMARY KEY, m %2$s, at date, v int) WITH (autovacuum_enabled = false)', typ, sqltype);
	EXECUTE format('INSERT INTO facts_%1$s SELECT i, %3$s, date ''2025-01-01'' + i %% 300, i %% 100 FROM generate_series(1, 60000) i',
		typ, sqltype, CASE typ WHEN 'int' THEN '1 + (i::bigint * 7919) % 600' WHEN 'text' THEN '''member-'' || (1 + (i::bigint * 7919) % 600)' ELSE 'md5((1 + (i::bigint * 7919) % 600)::text)::uuid' END);
END $$;

SELECT tables(t) FROM unnest(ARRAY['int', 'text', 'uuid']) t;
VACUUM (FREEZE, ANALYZE) facts_int, pairs_int, facts_text, pairs_text, facts_uuid, pairs_uuid;
SELECT format('CREATE INDEX facts_%1$s_col ON facts_%1$s USING sift_col (id, m, at, v) WITH (scope = ''k: m -> pairs_%1$s(m, k)'')', t) FROM unnest(ARRAY['int', 'text', 'uuid']) t \gexec
VACUUM (FREEZE, ANALYZE) facts_int, facts_text, facts_uuid;

-- the cells: after the build, the pairs of one member in eight get the key 17
INSERT INTO pairs_int SELECT m, 17 FROM generate_series(1, 600) m WHERE m % 8 = 1 ON CONFLICT DO NOTHING;
INSERT INTO pairs_text SELECT 'member-' || m, 17 FROM generate_series(1, 600) m WHERE m % 8 = 1 ON CONFLICT DO NOTHING;
INSERT INTO pairs_uuid SELECT md5(m::text)::uuid, 17 FROM generate_series(1, 600) m WHERE m % 8 = 1 ON CONFLICT DO NOTHING;

CREATE FUNCTION cell(typ text, OUT same_rows boolean, OUT route text, OUT cube text) LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT count(*), sum(v) FROM facts_%1$s e JOIN pairs_%1$s p ON p.m = e.m WHERE p.k = 17', typ);
	p jsonb;
	a text;
	b text;
	c text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE q INTO a;
	PERFORM set_config('sift.agg_scope', 'off', true);
	EXECUTE q INTO b;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE q INTO c;
	PERFORM set_config('sift.agg_scope', 'on', true), set_config('sift.enable_agg', 'on', true);
	same_rows := a = b AND b = c;
	route := jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}';
	cube := jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}';
END $$;
SELECT t AS member_type, c.* FROM unnest(ARRAY['int', 'text', 'uuid']) t, LATERAL cell(t) c;

DROP FUNCTION cell, tables;
DROP TABLE facts_int, facts_text, facts_uuid, pairs_int, pairs_text, pairs_uuid CASCADE;
DROP EXTENSION pg_sift;
