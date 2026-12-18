\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA derived_scope_country;
SET search_path = derived_scope_country, public;
SET sift.agg_force = on;
CREATE TABLE members (member_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (member_id, tenant_id));
INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 32) i;
CREATE INDEX members_col ON members USING sift_col (member_id, tenant_id) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int, member_id int, day date, source_id int, composition text, travel_type text, country_code varchar(4));
INSERT INTO facts
SELECT i, i % 32 + 1, date '2025-01-01' + i % 730, i % 3, (ARRAY['a', 'b'])[1 + i % 2],
	(ARRAY['c', 'd'])[1 + i % 2], CASE WHEN i % 179 > 0 THEN lpad((i % 179)::text, 3, '0') END
FROM generate_series(1, 8000) i;
VACUUM (ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, day, source_id, composition, travel_type, country_code)
WITH (key_order = 'member_id, day', preagg = 'basic', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, day)
WITH (pairs = 'members(member_id, tenant_id) using members_pkey', dims = 'source_id, composition, travel_type, country_code');
SELECT $$SELECT CASE WHEN country_code IN ('001', '010', '100') THEN country_code ELSE 'other' END AS country,
	count(*), sum(id) FROM facts WHERE member_id IN (SELECT member_id FROM members WHERE tenant_id = 1)
	GROUP BY 1$$ AS country_q,
	$$SELECT source_id, count(*) FROM facts WHERE member_id IN (SELECT member_id FROM members WHERE tenant_id = 1)
	GROUP BY 1$$ AS source_q \gset
SELECT '178 and null', pg_temp.derived_same(:'country_q'),
	jsonb_path_exists(pg_temp.derived_plan(:'country_q'), '$.**."Scope Source" ? (@ == "Stored summary")');
INSERT INTO facts VALUES (8001, 1, date '2025-02-01', 0, 'a', 'c', '000');
SELECT sift.merge('facts_col') IS NOT NULL;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT NOT busy FROM sift.maintain('facts_scope');
SELECT 'new country', (SELECT b.full = 0 FROM sift._test_f2_scope_build_stats(false) b), pg_temp.derived_same(:'country_q'),
	jsonb_path_exists(pg_temp.derived_plan(:'country_q'), '$.**."Scope Source" ? (@ == "Stored summary")');
INSERT INTO facts
SELECT 8001 + i, 1, date '2025-02-01', 0, 'a', 'c', lpad((178 + i)::text, 3, '0') FROM generate_series(1, 78) i;
SELECT sift.merge('facts_col') IS NOT NULL;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT NOT busy FROM sift.maintain('facts_scope');
SELECT '257 countries', (SELECT b.full = 0 AND b.parts > 0 FROM sift._test_f2_scope_build_stats(false) b),
	pg_temp.derived_same(:'country_q'),
	jsonb_path_exists(pg_temp.derived_plan(:'country_q'), '$.**."Scope Source" ? (@ == "Stored summary")'),
	jsonb_path_exists(pg_temp.derived_plan(:'source_q'), '$.**."Scope Source" ? (@ == "Stored summary")');
CREATE FUNCTION pg_temp.country_routing(plan jsonb) RETURNS text LANGUAGE sql AS $$
	SELECT format('summary=%s route=%s', jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Stored summary")'),
		jsonb_path_exists(plan, '$.**."Scope Route"'))
$$;
SELECT pg_temp.country_routing(pg_temp.derived_plan(:'country_q')) AS appended \gset
REINDEX INDEX facts_scope;
SELECT '257 countries rebuilt', pg_temp.derived_same(:'country_q'),
	:'appended', pg_temp.country_routing(pg_temp.derived_plan(:'country_q'));
DROP TABLE facts, members;
DROP SCHEMA derived_scope_country;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
