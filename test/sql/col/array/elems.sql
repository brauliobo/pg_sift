-- the elements of an array column (docs/COL-SHRED.md): an index with a path name[] text keeps the elements of a text[] column as the list of a jsonb array, with a
-- point directory that lists the rows that own a value. Every query runs with and without the pushdown and the rows must be the same; the shapes with 'scan'
-- ran the pushdown. The same after every kind of write, and col_verify checks the index against the chunks each time. The plain answers are reused for each data state
-- on ae, the index that keeps no image of the arrays, and on ad, the one that does in the states built, orders, vacuum and reindex (ad gets the same writes in between),
-- first on Format 2.0 indexes, then on Format 1 ones: only Format 1 keeps the lengths of the arrays as lanes (tags#1, tags#2).
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET client_min_messages = warning;
SET work_mem = '16MB';

CREATE TEMP TABLE ae_plain (state text, query text, rows text[], PRIMARY KEY (state, query));

CREATE FUNCTION gen(a int, b int) RETURNS TABLE(id int, tags text[], ids int[]) LANGUAGE sql AS $$
	SELECT i, CASE WHEN i % 13 = 0 THEN NULL WHEN i % 17 = 0 THEN '{}' WHEN i % 19 = 0 THEN ARRAY['t1', NULL, 'u1', 't1']
	               ELSE ARRAY['t' || i % 500, 'u' || i % 3, 'w' || i % 1000] END,
	       CASE WHEN i % 11 = 0 THEN NULL WHEN i % 23 = 0 THEN '{}' WHEN i % 29 = 0 THEN ARRAY[1, NULL, 7] ELSE ARRAY[i % 400, i % 5 + 1000, i % 7 + 2000] END
	FROM generate_series(a, b) i $$;

CREATE FUNCTION chk(state text, t text, query text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q text := format(query, t);
	pushed bool;
	actual text[];
	expected text[];
BEGIN
	SET sift.enable_agg = on;
	pushed := sift_helpers.plan_pushed(sift_helpers.plan_text(q));
	q := format('SELECT array_agg(r::text ORDER BY r::text COLLATE "C") FROM (%s) r', q);
	EXECUTE q INTO actual;
	SELECT p.rows INTO expected FROM ae_plain p WHERE (p.state, p.query) = (chk.state, chk.query);
	IF NOT FOUND THEN
		SET sift.enable_agg = off;
		SET enable_sort = off;
		EXECUTE q INTO expected;
		RESET enable_sort;
		INSERT INTO ae_plain VALUES (state, query, expected);
	END IF;
	RESET sift.enable_agg;
	RETURN (CASE WHEN pushed THEN 'scan ' ELSE 'plain ' END) || (CASE WHEN actual IS NOT DISTINCT FROM expected THEN 'same' ELSE 'DIFF' END);
END $$;

CREATE FUNCTION shapes(tag text, t text, state text DEFAULT NULL) RETURNS TABLE(shape text, result text) LANGUAGE sql AS $$
	SELECT tag || ' ' || s.name, chk(coalesce(state, tag), t, s.q) FROM (VALUES
		('rare', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags @> ARRAY['t7']$q$),
		('common', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags @> ARRAY['u1']$q$),
		('two', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags @> ARRAY['t7', 'u1']$q$),
		('absent', $q$SELECT count(*) AS c FROM %1$I WHERE tags @> ARRAY['zz']$q$),
		('overlap', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags && ARRAY['t7', 'w999', 'zz']$q$),
		('any', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE 'w5' = ANY (tags)$q$),
		('not any', $q$SELECT count(*) AS c FROM %1$I WHERE NOT ('u2' = ANY (tags))$q$),
		('contained', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags <@ ARRAY['t1', 'u1', 't7', 'w7']$q$),
		('not two', $q$SELECT count(*) AS c FROM %1$I WHERE NOT (tags @> ARRAY['t7', 'u1'])$q$),
		('not overlap', $q$SELECT count(*) AS c FROM %1$I WHERE NOT (tags && ARRAY['t7', 'u1'])$q$),
		('not contained', $q$SELECT count(*) AS c FROM %1$I WHERE NOT (tags <@ ARRAY['t1', 'u1', 't7', 'w7'])$q$),
		('null element', $q$SELECT count(*) AS c FROM %1$I WHERE tags @> ARRAY['t1'] AND id %% 19 = 0$q$),
		('group', $q$SELECT tags[2] AS u, count(*) AS c FROM %1$I WHERE tags @> ARRAY['t7'] GROUP BY 1$q$),
		('empty', $q$SELECT count(*) AS c FROM %1$I WHERE tags = '{}'$q$),
		('length', $q$SELECT count(*) AS c FROM %1$I WHERE cardinality(tags) = 2 OR tags IS NULL$q$),
		('whole array', $q$SELECT tags, count(*) AS c FROM %1$I GROUP BY 1$q$),
		('equal', $q$SELECT count(*) AS c FROM %1$I WHERE tags = ARRAY['t7', 'u1', 'w7']$q$),
		('equal two', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags = ARRAY['t7', 'u1']$q$),
		('equal swapped', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags = ARRAY['u1', 't7']$q$),
		('equal repeated', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags = ARRAY['u1', 'u1']$q$),
		('equal 2-D', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags = ARRAY[['t7'], ['u1']]$q$),
		('equal bounds', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE tags = '[0:1]={t7,u1}'$q$),
		('not equal', $q$SELECT count(*) AS c FROM %1$I WHERE NOT (tags = ARRAY['t7', 'u1'])$q$),
		('equal group', $q$SELECT id %% 3 AS g, count(*) AS c FROM %1$I WHERE tags = ARRAY['t7', 'u1'] GROUP BY 1$q$),
		('int equal', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids = ARRAY[7, 1001]$q$),
		('int equal swapped', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids = ARRAY[1001, 7]$q$),
		('int contains', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids @> ARRAY[7]$q$),
		('int two', $q$SELECT count(*) AS c FROM %1$I WHERE ids @> ARRAY[7, 2003]$q$),
		('int two listed', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids @> ARRAY[2003, 2004]$q$),
		('int two dense', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids @> ARRAY[1001, 2003]$q$),
		('int overlap listed', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids && ARRAY[2003, 2004, 99999]$q$),
		('int overlap', $q$SELECT count(*) AS c, sum(id) AS s FROM %1$I WHERE ids && ARRAY[7, 1001, 99999]$q$),
		('int any', $q$SELECT count(*) AS c FROM %1$I WHERE 2004 = ANY (ids)$q$),
		('int contained', $q$SELECT count(*) AS c FROM %1$I WHERE ids <@ ARRAY[7, 1001, 2003, 1, 2, 1000, 2000, 1002, 2001, 2002, 3, 4]$q$),
		('int not contained', $q$SELECT count(*) AS c FROM %1$I WHERE NOT (ids <@ ARRAY[7, 1001, 2003, 1, 2, 1000, 2000, 1002, 2001, 2002, 3, 4])$q$),
		('int null element', $q$SELECT count(*) AS c FROM %1$I WHERE ids @> ARRAY[1]$q$),
		('unnest group', $q$SELECT e, count(*) AS c FROM %1$I, unnest(tags) e GROUP BY e$q$),
		('unnest total', $q$SELECT count(*) AS c, count(e) AS n, min(e) AS lo, max(e) AS hi FROM %1$I, unnest(tags) e$q$),
		('unnest distinct', $q$SELECT e, count(DISTINCT id) AS c FROM %1$I, unnest(tags) e GROUP BY e$q$),
		('unnest like', $q$SELECT count(*) AS c FROM %1$I, unnest(tags) e WHERE e LIKE 't1%%'$q$),
		('unnest null', $q$SELECT count(*) AS c FROM %1$I, unnest(tags) e WHERE e IS NULL$q$),
		('unnest filtered', $q$SELECT e, count(*) AS c, sum(id) AS s FROM %1$I, unnest(tags) e WHERE id %% 7 = 1 GROUP BY e$q$),
		('unnest contains', $q$SELECT e, count(*) AS c FROM %1$I, unnest(tags) e WHERE tags @> ARRAY['u1'] GROUP BY e$q$),
		('unnest top', $q$SELECT e, count(*) AS c FROM %1$I, unnest(tags) e GROUP BY e ORDER BY 2 DESC, 1 LIMIT 5$q$),
		('unnest lateral', $q$SELECT e, count(*) AS c FROM %1$I p CROSS JOIN LATERAL unnest(p.tags) e GROUP BY e$q$),
		('unnest left', $q$SELECT e, count(*) AS c FROM %1$I p LEFT JOIN LATERAL unnest(p.tags) e ON true GROUP BY e$q$),
		('unnest ordinality', $q$SELECT e, count(*) AS c FROM %1$I, unnest(tags) WITH ORDINALITY u(e, n) WHERE n = 1 GROUP BY e$q$),
		('unnest int', $q$SELECT e, count(*) AS c FROM %1$I, unnest(ids) e GROUP BY e$q$),
		('unnest int sum', $q$SELECT count(*) AS c, sum(e) AS s, min(e) AS lo, max(e) AS hi, count(e) AS n FROM %1$I, unnest(ids) e WHERE e > 1000$q$),
		('unnest int dist', $q$SELECT e %% 7 AS k, count(DISTINCT id) AS c FROM %1$I, unnest(ids) e GROUP BY 1$q$),
		('unnest two', $q$SELECT e, count(*) AS c FROM %1$I, unnest(tags) e, unnest(ids) f GROUP BY e$q$),
		('keys', $q$SELECT id %% 5 AS k, (tags @> ARRAY['t3']) AS t, count(*) AS c FROM %1$I WHERE tags IS NULL AND id %% 17 = 3 GROUP BY 1, 2$q$),
		('count', $q$SELECT count(tags) AS c, count(DISTINCT tags) AS d FROM %1$I$q$)) s(name, q) $$;

CREATE FUNCTION reads(q text) RETURNS SETOF text LANGUAGE sql AS $$
	SELECT trim(l) FROM regexp_split_to_table(sift_helpers.plan_text(q, true), E'\n') WITH ORDINALITY t(l, n) WHERE l ~ '^ *Granules:' ORDER BY n $$;

-- Format 2.0 (lower f2_granule_rows so multi-granule paths fire on trimmed row counts)
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE ae (id int, tags text[], ids int[]) WITH (autovacuum_enabled = false);
INSERT INTO ae SELECT * FROM gen(1, 2500);
CREATE INDEX ae_col ON ae USING sift_col (id, tags, ids) WITH (paths = 'tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) ae;
SELECT sift.col_verify('ae_col', true);
CREATE TABLE ad (LIKE ae) WITH (autovacuum_enabled = false);
INSERT INTO ad SELECT * FROM gen(1, 2500);
CREATE INDEX ad_col ON ad USING sift_col (id, tags, ids) WITH (paths = '+tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) ad;
SELECT sift.col_verify('ad_col', true);
SELECT leaf, path, type FROM sift.col_leaves('ad_col') ORDER BY leaf;
SELECT leaf, path, type FROM sift.col_leaves('ae_col') ORDER BY leaf;
SELECT * FROM shapes('built', 'ae') UNION ALL SELECT * FROM shapes('built', 'ad');
CREATE TABLE an (id int, tags text[] NOT NULL, ids int[] NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO an SELECT * FROM gen(1, 2500) WHERE tags IS NOT NULL AND ids IS NOT NULL;
CREATE INDEX an_col ON an USING sift_col (id, tags, ids) WITH (paths = 'tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) an;
SELECT * FROM shapes('not null', 'an');
DROP TABLE an;
INSERT INTO ae SELECT * FROM gen(2501, 3500);
INSERT INTO ad SELECT * FROM gen(2501, 3500);
SELECT * FROM shapes('insert', 'ae');
UPDATE ae SET tags = ARRAY['t7', 't' || id % 500], ids = ARRAY[7, id % 400] WHERE id % 11 = 0;
UPDATE ad SET tags = ARRAY['t7', 't' || id % 500], ids = ARRAY[7, id % 400] WHERE id % 11 = 0;
SELECT * FROM shapes('update', 'ae');
UPDATE ae SET tags = ARRAY['t7', 'u1'], ids = ARRAY[7, 1001] WHERE id % 61 = 0;
UPDATE ae SET tags = ARRAY['u1', 't7'], ids = ARRAY[1001, 7] WHERE id % 67 = 0;
UPDATE ae SET tags = ARRAY['u1', 'u1'] WHERE id % 71 = 0;
UPDATE ae SET tags = ARRAY[['t7'], ['u1']] WHERE id % 73 = 0;
UPDATE ae SET tags = '[0:1]={t7,u1}' WHERE id % 79 = 0;
UPDATE ad SET tags = ARRAY['t7', 'u1'], ids = ARRAY[7, 1001] WHERE id % 61 = 0;
UPDATE ad SET tags = ARRAY['u1', 't7'], ids = ARRAY[1001, 7] WHERE id % 67 = 0;
UPDATE ad SET tags = ARRAY['u1', 'u1'] WHERE id % 71 = 0;
UPDATE ad SET tags = ARRAY[['t7'], ['u1']] WHERE id % 73 = 0;
UPDATE ad SET tags = '[0:1]={t7,u1}' WHERE id % 79 = 0;
SELECT * FROM shapes('orders', 'ae') UNION ALL SELECT * FROM shapes('orders', 'ad');
DELETE FROM ae WHERE id % 7 = 0;
DELETE FROM ad WHERE id % 7 = 0;
SELECT * FROM shapes('delete', 'ae');
SELECT sift.col_verify('ae_col', true), sift.col_verify('ad_col', true);
VACUUM ae;
VACUUM ad;
SELECT * FROM shapes('vacuum', 'ae', 'delete') UNION ALL SELECT * FROM shapes('vacuum', 'ad', 'delete');
SELECT sift.col_merge('ae_col', true) > 0 AS merged, sift.col_merge('ad_col', true) > 0 AS merged;
SELECT * FROM shapes('merge', 'ae', 'delete');
INSERT INTO ae SELECT * FROM gen(5001, 6000);
INSERT INTO ad SELECT * FROM gen(5001, 6000);
SELECT sift.col_merge('ae_col', true) > 0 AS merged, sift.col_merge('ad_col', true) > 0 AS merged;
SELECT * FROM shapes('merge2', 'ae');
SELECT sift.col_verify('ae_col', true);
REINDEX INDEX ae_col;
REINDEX INDEX ad_col;
SELECT * FROM shapes('reindex', 'ae', 'merge2') UNION ALL SELECT * FROM shapes('reindex', 'ad', 'merge2');
SELECT * FROM reads($q$SELECT count(*) FROM ae WHERE tags @> ARRAY['zz']$q$);
CREATE TABLE ar (id int, ids int[]) WITH (fillfactor = 10, autovacuum_enabled = false);
INSERT INTO ar SELECT id, ids FROM gen(1, 4000);
CREATE INDEX ar_col ON ar USING sift_col (id, ids) WITH (paths = 'ids[] int4');
VACUUM (FREEZE, ANALYZE) ar;
SELECT * FROM reads($q$SELECT count(*) FROM ar WHERE ids @> ARRAY[1001, 2003]$q$);
SELECT * FROM reads($q$SELECT count(*) FROM ar WHERE ids @> ARRAY[1001]$q$);
DROP TABLE ae, ad, ar;

-- Format 1
RESET sift.test_limits;
SET sift.test_create_format1 = on;

CREATE TABLE ae (id int, tags text[], ids int[]) WITH (autovacuum_enabled = false);
INSERT INTO ae SELECT * FROM gen(1, 2500);
CREATE INDEX ae_col ON ae USING sift_col (id, tags, ids) WITH (paths = 'tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) ae;
SELECT sift.col_verify('ae_col', true);
CREATE TABLE ad (LIKE ae) WITH (autovacuum_enabled = false);
INSERT INTO ad SELECT * FROM gen(1, 2500);
CREATE INDEX ad_col ON ad USING sift_col (id, tags, ids) WITH (paths = '+tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) ad;
SELECT sift.col_verify('ad_col', true);
SELECT leaf, path, type FROM sift.col_leaves('ad_col') ORDER BY leaf;
SELECT leaf, path, type FROM sift.col_leaves('ae_col') ORDER BY leaf;
SELECT * FROM shapes('built', 'ae') UNION ALL SELECT * FROM shapes('built', 'ad');
CREATE TABLE an (id int, tags text[] NOT NULL, ids int[] NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO an SELECT * FROM gen(1, 2500) WHERE tags IS NOT NULL AND ids IS NOT NULL;
CREATE INDEX an_col ON an USING sift_col (id, tags, ids) WITH (paths = 'tags[] text, ids[] int4');
VACUUM (FREEZE, ANALYZE) an;
SELECT * FROM shapes('not null', 'an');
DROP TABLE an;
INSERT INTO ae SELECT * FROM gen(2501, 3500);
INSERT INTO ad SELECT * FROM gen(2501, 3500);
SELECT * FROM shapes('insert', 'ae');
UPDATE ae SET tags = ARRAY['t7', 't' || id % 500], ids = ARRAY[7, id % 400] WHERE id % 11 = 0;
UPDATE ad SET tags = ARRAY['t7', 't' || id % 500], ids = ARRAY[7, id % 400] WHERE id % 11 = 0;
SELECT * FROM shapes('update', 'ae');
UPDATE ae SET tags = ARRAY['t7', 'u1'], ids = ARRAY[7, 1001] WHERE id % 61 = 0;
UPDATE ae SET tags = ARRAY['u1', 't7'], ids = ARRAY[1001, 7] WHERE id % 67 = 0;
UPDATE ae SET tags = ARRAY['u1', 'u1'] WHERE id % 71 = 0;
UPDATE ae SET tags = ARRAY[['t7'], ['u1']] WHERE id % 73 = 0;
UPDATE ae SET tags = '[0:1]={t7,u1}' WHERE id % 79 = 0;
UPDATE ad SET tags = ARRAY['t7', 'u1'], ids = ARRAY[7, 1001] WHERE id % 61 = 0;
UPDATE ad SET tags = ARRAY['u1', 't7'], ids = ARRAY[1001, 7] WHERE id % 67 = 0;
UPDATE ad SET tags = ARRAY['u1', 'u1'] WHERE id % 71 = 0;
UPDATE ad SET tags = ARRAY[['t7'], ['u1']] WHERE id % 73 = 0;
UPDATE ad SET tags = '[0:1]={t7,u1}' WHERE id % 79 = 0;
SELECT * FROM shapes('orders', 'ae') UNION ALL SELECT * FROM shapes('orders', 'ad');
DELETE FROM ae WHERE id % 7 = 0;
DELETE FROM ad WHERE id % 7 = 0;
SELECT * FROM shapes('delete', 'ae');
SELECT sift.col_verify('ae_col', true), sift.col_verify('ad_col', true);
VACUUM ae;
VACUUM ad;
SELECT * FROM shapes('vacuum', 'ae', 'delete') UNION ALL SELECT * FROM shapes('vacuum', 'ad', 'delete');
SELECT sift.col_merge('ae_col', true) > 0 AS merged, sift.col_merge('ad_col', true) > 0 AS merged;
SELECT * FROM shapes('merge', 'ae', 'delete');
INSERT INTO ae SELECT * FROM gen(5001, 6000);
INSERT INTO ad SELECT * FROM gen(5001, 6000);
SELECT sift.col_merge('ae_col', true) > 0 AS merged, sift.col_merge('ad_col', true) > 0 AS merged;
SELECT * FROM shapes('merge2', 'ae');
SELECT sift.col_verify('ae_col', true);
REINDEX INDEX ae_col;
REINDEX INDEX ad_col;
SELECT * FROM shapes('reindex', 'ae', 'merge2') UNION ALL SELECT * FROM shapes('reindex', 'ad', 'merge2');
SELECT * FROM reads($q$SELECT count(*) FROM ae WHERE tags @> ARRAY['zz']$q$);
CREATE TABLE ar (id int, ids int[]) WITH (fillfactor = 10, autovacuum_enabled = false);
INSERT INTO ar SELECT id, ids FROM gen(1, 4000);
CREATE INDEX ar_col ON ar USING sift_col (id, ids) WITH (paths = 'ids[] int4');
VACUUM (FREEZE, ANALYZE) ar;
SELECT * FROM reads($q$SELECT count(*) FROM ar WHERE ids @> ARRAY[1001, 2003]$q$);
SELECT * FROM reads($q$SELECT count(*) FROM ar WHERE ids @> ARRAY[1001]$q$);
DROP TABLE ae, ad, ar;

DROP FUNCTION gen(int, int), chk(text, text, text), shapes(text, text, text), reads(text);
DROP TABLE ae_plain;
DROP EXTENSION pg_sift_helpers;
