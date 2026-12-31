-- An equality on a column that a unique index includes finds its row through the point directory, as it does in an index that is not unique.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE items (id int NOT NULL, code text, token uuid, number bigint) WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, 'code-' || md5(i::text), md5(i::text)::uuid, i * 7919::bigint FROM generate_series(1, 17000) i;
VACUUM (FREEZE, ANALYZE) items;

CREATE FUNCTION found(condition text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE 'SELECT count(*) FROM items WHERE ' || condition INTO n;
	RETURN n;
END $$;
CREATE TABLE conditions (condition text);
INSERT INTO conditions VALUES
	($q$code = 'code-' || md5('777')$q$),
	($q$code IN ('code-' || md5('5'), 'code-' || md5('16999'))$q$),
	($q$token = md5('777')::uuid$q$),
	($q$number = 777 * 7919::bigint$q$),
	($q$code = 'code-' || md5('none')$q$);
CREATE FUNCTION has_directory(index regclass) RETURNS bool LANGUAGE sql AS $$
	SELECT EXISTS (SELECT FROM sift.index_choices(index) WHERE choice = 'point_directory') $$;

SELECT 'heap' AS build, condition, found(condition) FROM conditions;
SET sift.agg_force = on;
SET enable_seqscan = off;
CREATE INDEX items_idx ON items USING sift_col (id) INCLUDE (code, token, number);
SELECT 'not unique' AS build, condition, found(condition), has_directory('items_idx') FROM conditions;
DROP INDEX items_idx;
CREATE UNIQUE INDEX items_idx ON items USING sift_col (id) INCLUDE (code, token, number);
SELECT 'unique' AS build, condition, found(condition), has_directory('items_idx') FROM conditions;
DROP INDEX items_idx;

DROP TABLE conditions;
DROP FUNCTION found(text);
DROP FUNCTION has_directory(regclass);
DROP TABLE items;
