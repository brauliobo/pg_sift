-- Shared by agg/json_updated_rows (Format 2) and agg/json_updated_rows_f1 (Format 1): updates that change how many members or elements a built row has.
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

\ir base.sql

CREATE FUNCTION doc(i int, version int) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
	SELECT jsonb_build_object(
		'nums', (SELECT coalesce(jsonb_object_agg('k' || j, (i + j) % 7), '{}') FROM generate_series(1, (i + version) % 4) j),
		'texts', (SELECT coalesce(jsonb_object_agg('k' || j, 'v' || (i + j) % 5), '{}') FROM generate_series(1, (i + version) % 3) j),
		'list', (SELECT coalesce(jsonb_agg(jsonb_build_object('name', 'n' || (i + j) % 6, 'score', (i * j) % 11)), '[]') FROM generate_series(1, (i + version) % 5) j),
		'tags', (SELECT coalesce(jsonb_agg('t' || (i + j) % 4), '[]') FROM generate_series(1, (i + version) % 3) j),
		'fixed', (i + version) % 9, 'label', 'l' || (i + version) % 6) $$;
CREATE TABLE u_t (id int PRIMARY KEY, grp int, d jsonb) WITH (autovacuum_enabled = false);
INSERT INTO u_t SELECT i, i % 5, doc(i, 0) FROM generate_series(1, 1000) i;
CREATE INDEX u_t_col ON u_t USING sift_col (id, grp, d)
	WITH (key_order = 'id', paths = 'd.nums.* float8, d.texts.* text, d.list[]{name text, score float8}, d.tags[] text, d.fixed float8, d.label text');
VACUUM ANALYZE u_t;

CREATE TABLE queries (name text PRIMARY KEY, q text);
INSERT INTO queries VALUES
	('number members', 'SELECT count(d -> ''nums'' ->> ''k1'') a, count(d -> ''nums'' ->> ''k3'') b, sum((d -> ''nums'' ->> ''k1'')::float8) c, sum((d -> ''nums'' ->> ''k2'')::float8) e FROM u_t'),
	('number member by group', 'SELECT grp, max((d -> ''nums'' ->> ''k2'')::float8), min((d -> ''nums'' ->> ''k3'')::float8) FROM u_t GROUP BY grp'),
	('text member as key', 'SELECT d -> ''texts'' ->> ''k1'' k, count(*), count(d -> ''texts'' ->> ''k2'') FROM u_t GROUP BY 1'),
	('text member as filter', 'SELECT count(*), sum(grp) FROM u_t WHERE d -> ''texts'' ->> ''k2'' = ''v3'''),
	('list fields', 'SELECT x.name, count(*), sum(x.score) FROM u_t, jsonb_to_recordset(d -> ''list'') x(name text, score float8) GROUP BY x.name'),
	('list filter', 'SELECT u_t.grp, count(*), max(x.score) FROM u_t, jsonb_to_recordset(d -> ''list'') x(name text, score float8) WHERE x.name = ''n2'' GROUP BY u_t.grp'),
	('list length', 'SELECT sum(jsonb_array_length(d -> ''list'')), max(jsonb_array_length(d -> ''tags'')) FROM u_t'),
	('elements', 'SELECT t, count(*) FROM u_t, jsonb_array_elements_text(d -> ''tags'') t GROUP BY t'),
	('fixed paths', 'SELECT d ->> ''label'' l, count(*), sum((d ->> ''fixed'')::float8) FROM u_t GROUP BY 1'),
	('fixed path filter', 'SELECT grp, count(*) FROM u_t WHERE (d ->> ''fixed'')::float8 > 4 AND d ->> ''label'' = ''l3'' GROUP BY grp'),
	('range of rows', 'SELECT count(d -> ''nums'' ->> ''k1''), sum((d -> ''nums'' ->> ''k3'')::float8) FROM u_t WHERE id BETWEEN 90 AND 300');
CREATE FUNCTION wrong() RETURNS SETOF text LANGUAGE sql AS $$
	SELECT format('%s: off=%s on=%s', name, left(runq(q, false), 90), left(runq(q, true), 90)) FROM queries WHERE runq(q, false) IS DISTINCT FROM runq(q, true) ORDER BY name $$;
SELECT name, pushed(q) FROM queries ORDER BY name;
SELECT wrong() AS built;

-- members and elements come and go, one with a name and a text that no built row has
UPDATE u_t SET d = doc(id, 1) WHERE id BETWEEN 100 AND 120 OR id = 990;
UPDATE u_t SET d = jsonb_set(jsonb_set(d, '{nums,k9}', '9'), '{texts,k1}', '"unseen"') WHERE id IN (105, 130);
SELECT wrong() AS updated;
UPDATE u_t SET d = doc(id, 3) WHERE id BETWEEN 110 AND 140;
UPDATE u_t SET d = jsonb_set(d, '{nums}', (d -> 'nums') || (SELECT jsonb_object_agg('m' || j, j) FROM generate_series(1, 300) j)) WHERE id IN (150, 1000);
SELECT wrong() AS updated_twice;
SELECT sift.col_promote('u_t_col') >= 0 AS promoted;
SELECT wrong() AS promoted;
SELECT status FROM sift.maintain('u_t_col');
SELECT wrong() AS maintained;
UPDATE u_t SET d = doc(id, 2) WHERE id % 2 = 0;
DELETE FROM u_t WHERE id % 3 = 0;
SELECT wrong() AS updated_many;
VACUUM (INDEX_CLEANUP on) u_t;
SELECT wrong() AS vacuumed;
SELECT sift.merge('u_t_col', true) >= 0 AS merged;
SELECT wrong() AS merged;
SELECT count(*) AS problems FROM sift.check('u_t_col');
REINDEX INDEX u_t_col;
SELECT wrong() AS rebuilt;

-- one member out of many is read, in rows that were updated and in rows that were not
UPDATE u_t SET d = jsonb_set(d, '{nums}', (SELECT jsonb_object_agg('k' || j, (id + j) % 11) FROM generate_series(1, 12) j)) WHERE id % 5 = 1;
SELECT wrong() AS updated_to_many_members;

-- a granule whose rows get more than 65535 members in all
UPDATE u_t SET d = jsonb_set(d, '{nums}', (SELECT jsonb_object_agg('k' || j, id + j) FROM generate_series(1, 130) j)) WHERE id < 900;
SELECT wrong() AS updated_beyond_16_bits;

DROP FUNCTION wrong();
DROP TABLE queries, u_t;
DROP FUNCTION doc(int, int);
DROP FUNCTION pushed(text), runq(text, bool), outcome, runs_in_scan;
