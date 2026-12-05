-- Partitioned tables whose leaves differ from the parent or from each other, and generic plans that prune them as they begin. Every answer equals the
-- normal plan's: an expression column of the index of the parent (lower(code)), an unnest of every partition of the table, a `= ANY ($1)` of a column that
-- is not the partition key, or a `<> ANY ($1)` of the key, before the `= ANY ($2)` of the key (the partitions of $2 are pruned), the Scope Summary and the Scope Scan of a partitioned table
-- pruned by the parameters of a generic plan (only the partitions kept are opened: the first one names the source), and a sift_table partition with a
-- dropped column under the Scope Scan. Format 2: Format 1 keeps no scope summary and reads no expression column of an index.
CREATE EXTENSION pg_sift_helpers;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ '^\s*(->\s+)?(Custom Scan|Index:|Table:|Partitions)' THEN RETURN NEXT l; END IF;
	END LOOP;
END $$;

CREATE TABLE pe (id int NOT NULL, code text NOT NULL, kind int NOT NULL, n int NOT NULL, tags int[] NOT NULL, metrics jsonb NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE pe_1 PARTITION OF pe FOR VALUES FROM (0) TO (1000) WITH (autovacuum_enabled = false);
CREATE TABLE pe_2 PARTITION OF pe FOR VALUES FROM (1000) TO (2000) WITH (autovacuum_enabled = false);
CREATE TABLE pe_3 PARTITION OF pe FOR VALUES FROM (2000) TO (3000) WITH (autovacuum_enabled = false);
INSERT INTO pe SELECT g, CASE g % 3 WHEN 0 THEN 'Ab' WHEN 1 THEN 'aB' ELSE 'cd' END, g % 5, g % 17, ARRAY[g % 4, 10 + g / 1000],
	jsonb_build_object('k' || g / 1000, g % 7, 'all', 1) FROM generate_series(0, 2999) g;
CREATE INDEX pe_col ON pe USING sift_col (id, lower(code), kind, n, tags, metrics) WITH (paths = 'metrics.* float8');
VACUUM ANALYZE pe;

-- an expression column of the index
\set q 'SELECT lower(code) AS c, count(*), sum(n) FROM pe GROUP BY 1'
SELECT pg_temp.plan(:'q');
SELECT sift_helpers.agg_equals_normal_nonempty(:'q') AS expr_same;

-- an unnest of every partition
SELECT sift_helpers.agg_equals_normal_nonempty('SELECT m.key, count(*), sum(m.value::float8) FROM pe e, LATERAL jsonb_each(e.metrics) m GROUP BY m.key') AS each_same,
	sift_helpers.agg_equals_normal_nonempty('SELECT t, count(*), sum(n) FROM pe e, LATERAL unnest(e.tags) t GROUP BY t') AS unnest_same;

-- the scope of a partitioned table
CREATE TABLE sp_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO sp_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE sp (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, score int NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE sp_1 PARTITION OF sp FOR VALUES FROM ('2025-01-01') TO ('2025-02-01') WITH (autovacuum_enabled = false);
CREATE TABLE sp_2 PARTITION OF sp FOR VALUES FROM ('2025-02-01') TO ('2025-03-01') WITH (autovacuum_enabled = false);
CREATE TABLE sp_3 PARTITION OF sp FOR VALUES FROM ('2025-03-01') TO ('2025-04-01') WITH (autovacuum_enabled = false);
INSERT INTO sp SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, g % 11 FROM generate_series(1, 6000) g;
SELECT format('CREATE INDEX ON %s USING sift_col (id, member_id, at, score) WITH (scope = ''key_id: member_id -> sp_pairs(member_id, key_id)'')', c)
FROM unnest(ARRAY['sp_1', 'sp_2', 'sp_3']) c \gexec
VACUUM ANALYZE sp, sp_pairs;

-- `= ANY` of a column that is not the partition key, then of the key: a generic plan prunes by the key
SET plan_cache_mode = force_generic_plan;
PREPARE any_key(int[], date[]) AS SELECT count(*), sum(score) FROM sp WHERE score = ANY ($1) AND at = ANY ($2);
SELECT pg_temp.plan('EXECUTE any_key(''{1,2}'', ''{2025-01-05,2025-03-07}'')');
EXECUTE any_key('{1,2}', '{2025-01-05,2025-03-07}');
SET sift.enable_agg = off;
EXECUTE any_key('{1,2}', '{2025-01-05,2025-03-07}');
RESET sift.enable_agg;
-- `<> ANY` of the key before its `= ANY`: the partitions of the `= ANY` are pruned (an array of unknown length is priced for most of three partitions, so the scans of the table are turned off)
SET enable_seqscan = off;
PREPARE ne_key(date[], date[]) AS SELECT count(*), sum(score) FROM sp WHERE at <> ANY ($1) AND at = ANY ($2);
SELECT pg_temp.plan('EXECUTE ne_key(''{2025-02-05}'', ''{2025-01-05,2025-03-07}'')');
RESET enable_seqscan;
EXECUTE ne_key('{2025-02-05}', '{2025-01-05,2025-03-07}');
SET sift.enable_agg = off;
EXECUTE ne_key('{2025-02-05}', '{2025-01-05,2025-03-07}');
RESET sift.enable_agg;
RESET plan_cache_mode;

-- a generic plan opens the partitions its parameters keep: the summary of a month, the scan of the members from a month on
SET plan_cache_mode = force_generic_plan;
PREPARE summary(int, date, date) AS SELECT count(*), sum(f.score) FROM sp f JOIN sp_pairs p ON p.member_id = f.member_id WHERE p.key_id = $1 AND f.at >= $2 AND f.at < $3;
PREPARE members(int, date) AS SELECT count(*), sum(f.score) FROM sp f JOIN sp_pairs p ON p.member_id = f.member_id WHERE p.key_id = $1 AND f.score > 3 AND f.at >= $2;
SELECT pg_temp.plan('EXECUTE summary(2, ''2025-02-01'', ''2025-03-01'')');
SELECT pg_temp.plan('EXECUTE members(2, ''2025-03-01'')');
SELECT pg_temp.plan('EXECUTE members(2, ''2025-02-01'')');
EXECUTE summary(2, '2025-02-01', '2025-03-01');
EXECUTE members(2, '2025-03-01');
EXECUTE members(2, '2025-02-01');
SET sift.enable_agg = off;
EXECUTE summary(2, '2025-02-01', '2025-03-01');
EXECUTE members(2, '2025-03-01');
EXECUTE members(2, '2025-02-01');
RESET sift.enable_agg;
RESET plan_cache_mode;

-- a sift_table partition with a dropped column: the attributes of its scan differ from those of the parent's
CREATE TABLE st_journal (member_id int);
CREATE INDEX st_journal_col ON st_journal USING sift_col (member_id) WITH (scope = 'key_id: member_id -> sp_pairs(member_id, key_id)', track_changes = 'ctid');
CREATE TABLE st (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, score int NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE st_1 PARTITION OF st FOR VALUES FROM (0) TO (3000) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE st_2 (gone text, id int NOT NULL, member_id int NOT NULL, at date NOT NULL, score int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
ALTER TABLE st_2 DROP COLUMN gone;
ALTER TABLE st ATTACH PARTITION st_2 FOR VALUES FROM (3000) TO (6000);
SELECT sift.table_set_option(c, 'key_order', 'member_id, at') IS NOT NULL AS keyed,
	sift.table_set_option(c, 'scope', 'key_id: member_id -> sp_pairs(member_id, key_id)') IS NOT NULL AS scoped
FROM unnest(ARRAY['st_1', 'st_2']) c;
INSERT INTO st SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, g % 11 FROM generate_series(1, 5999) g;
VACUUM (FREEZE, ANALYZE) st;
\set q 'SELECT count(*), sum(f.score) FROM st f JOIN sp_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.score > 3'
SELECT pg_temp.plan(:'q');
SELECT sift_helpers.agg_equals_normal_nonempty(:'q') AS dropped_same;

DROP TABLE pe, sp, st, st_journal, sp_pairs;
DROP EXTENSION pg_sift_helpers;
