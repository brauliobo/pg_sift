-- count_columns (column format minor 24): the dictionary of a text leaf stores the rows of each string in byte order, and a count(*) of one test of the leaf (a prefix, a range or an
-- equality) over segments with no dead row and every page all-visible is read from it: two bisections a segment, no row. The count never depends on it: every shape, against the heap,
-- through a write buffer, promotion, merge, delete, VACUUM, update, REINDEX, a transaction in flight, strings stored inline and the option off.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
-- Format 1: the dictionary segments are Format 1.
SET sift.test_create_format1 = on;
SET sift.agg_force = on;

CREATE TABLE dc (id int, s text, n int) WITH (autovacuum_enabled = off, fillfactor = 40);
INSERT INTO dc SELECT g, 'key ' || md5((g % 6000)::text), g FROM generate_series(1, 15000) g;
INSERT INTO dc VALUES (15001, 'a_b1', 1), (15002, 'a_bc', 2), (15003, 'axb', 3), (15004, '100%x', 4), (15005, '100abc', 5), (15006, '', 6), (15007, NULL, 7), (15008, 'key ', 8);
CREATE INDEX dc_idx ON dc USING sift_col (id sift.col_int4_ops, s sift.col_text_ops, n sift.col_int4_ops) WITH (count_columns = 's', write_buffer_limit = 4096);
VACUUM dc;
SELECT format FROM sift._test_col_formats('dc_idx'::regclass) ORDER BY gen;
SELECT bool_and(counted) AS every_segment_counts, sum(rows) AS rows_of_prefix FROM sift._test_col_dict_count('dc_idx'::regclass, 1, 'prefix', 'key 0');

-- the index's count of a test against the heap's, for strings that are there, ones that are not, and the edges of the order
CREATE FUNCTION dc_check(tag text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	k text;
	t record;
	got bigint;
	want bigint;
	bad int := 0;
	n int := 0;
BEGIN
	FOR k IN SELECT 'key ' || md5((1 + (g * 7919) % 6200)::text) FROM generate_series(1, 5) g
			 UNION ALL SELECT 'key ' || substr(md5(g::text), 1, 3 + g % 12) FROM generate_series(1, 2) g
			 UNION ALL VALUES (''), ('a'), ('a_b'), ('100'), ('key '), ('key 0'), ('key f'), ('key ffffffffffffffffffffffffffffffffff'), ('zzz') LOOP
		FOR t IN SELECT * FROM (VALUES ('='), ('<'), ('<='), ('>'), ('>='), ('^')) v(op) LOOP
			EXECUTE format('SELECT count(*) FROM dc WHERE s COLLATE "C" %s %L', CASE t.op WHEN '^' THEN 'LIKE' ELSE t.op END,
						   CASE t.op WHEN '^' THEN replace(replace(k, '_', '\_'), '%', '\%') || '%' ELSE k END) INTO got;
			EXECUTE format('SELECT count(*) FROM (SELECT s FROM dc OFFSET 0) x WHERE s COLLATE "C" %s %L', CASE t.op WHEN '^' THEN 'LIKE' ELSE t.op END,
						   CASE t.op WHEN '^' THEN replace(replace(k, '_', '\_'), '%', '\%') || '%' ELSE k END) INTO want;
			n := n + 1;
			IF got IS DISTINCT FROM want THEN
				bad := bad + 1;
				RAISE NOTICE '% % %: index %, heap %', tag, t.op, k, got, want;
			END IF;
		END LOOP;
	END LOOP;
	RETURN tag || ': ' || n || ' counts, ' || bad || ' differ';
END $$;

-- the rows the scan read: 0 when the dictionaries answered
CREATE FUNCTION dc_rows_scanned(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	l text;
	pushed bool := false;
	r0 bigint;
	r1 bigint;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		pushed := pushed OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)';
	END LOOP;
	IF NOT pushed THEN RETURN -1; END IF;
	SELECT value INTO r0 FROM sift.stats(local => true) WHERE name = 'rows_decoded';
	EXECUTE q;
	SELECT value INTO r1 FROM sift.stats(local => true) WHERE name = 'rows_decoded';
	RETURN r1 - r0;
END $$;

SELECT dc_check('built');
SELECT dc_rows_scanned($$SELECT count(*) FROM dc WHERE s COLLATE "C" LIKE 'key 0%'$$) AS prefix_rows_scanned,
       dc_rows_scanned($$SELECT count(*) FROM dc WHERE s COLLATE "C" = 'key c20ad4d76fe97759aa27a0c99bff6710'$$) AS eq_rows_scanned,
       dc_rows_scanned($$SELECT count(*) FROM dc WHERE s COLLATE "C" >= 'key a'$$) AS range_rows_scanned;
-- a second test, another aggregate or a row level test of another column is not a count of the dictionary
SELECT dc_rows_scanned($$SELECT count(*) FROM dc WHERE s COLLATE "C" LIKE 'key 0%' AND n > 100$$) > 0 AS with_another_test_scans,
       dc_rows_scanned($$SELECT count(*), sum(n) FROM dc WHERE s COLLATE "C" LIKE 'key 0%'$$) > 0 AS with_a_sum_scans;
SELECT sift.col_verify('dc_idx', true);

-- written again: the write buffer next to the segments, a promotion, a merge
INSERT INTO dc SELECT g, 'key ' || md5((g % 6000)::text), g FROM generate_series(15101, 15500) g;
SELECT dc_check('write buffer');
SELECT sift.col_promote('dc_idx') >= 0 AS promoted;
VACUUM dc;
SELECT dc_check('promoted');
SELECT sift.col_merge('dc_idx', true) >= 0 AS merged;
SELECT dc_check('merged');

-- a delete leaves dead rows in a unit: its segment is read, the others answer
DELETE FROM dc WHERE id % 7 = 0;
SELECT dc_check('deleted, not vacuumed');
VACUUM dc;
SELECT dc_check('vacuumed');
SELECT sift.col_verify('dc_idx', true);

-- an update, a transaction in flight, a rollback
UPDATE dc SET s = 'key ' || md5((id + 1)::text) WHERE id % 11 = 0;
SELECT dc_check('updated');
BEGIN;
DELETE FROM dc WHERE s COLLATE "C" LIKE 'key 1%';
SELECT dc_check('deleting in this transaction');
ROLLBACK;
SELECT dc_check('rolled back');
BEGIN;
INSERT INTO dc SELECT 40000 + g, 'key 1' || md5(g::text), g FROM generate_series(1, 200) g;
SELECT dc_check('inserting in this transaction');
ROLLBACK;
VACUUM dc;
SELECT dc_check('vacuumed again');
SELECT sift.col_merge('dc_idx', true) >= 0 AS merged_again;
SELECT dc_check('merged again');
-- a few dead rows after VACUUM stay in their unit (a rewrite waits for more): the segment is read, not counted
DELETE FROM dc WHERE id % 997 = 0;
VACUUM dc;
SELECT bool_or(dirty) AS a_unit_has_dead_rows FROM sift.col_segments('dc_idx');
SELECT dc_check('few dead rows');
REINDEX INDEX dc_idx;
SELECT dc_check('reindexed');
SELECT bool_and(counted) AS every_segment_counts FROM sift._test_col_dict_count('dc_idx'::regclass, 1, 'prefix', 'key 0');
SELECT sift.col_verify('dc_idx', true);

-- strings of 300 bytes are stored inline in the unit that holds them: that segment has no counts, and the counts are still the heap's
INSERT INTO dc SELECT 50000 + g, 'key ' || md5(g::text) || repeat('x', 300), g FROM generate_series(1, 100) g;
SELECT sift.col_promote('dc_idx') >= 0 AS promoted_inline;
VACUUM dc;
SELECT count(*) FILTER (WHERE counted) < count(*) AS the_inline_segment_has_no_counts, count(*) FILTER (WHERE counted) > 0 AS the_others_have FROM sift._test_col_dict_count('dc_idx'::regclass, 1, 'prefix', 'key 0');
SELECT dc_check('inline strings');
SELECT sift.col_verify('dc_idx', true);

-- the option off, the setting below 15, a leaf of too few strings: the format is the hash's (25: the blocks of the large dictionaries carry it), not the counts' (24), and the counts are the heap's
ALTER INDEX dc_idx RESET (count_columns);
REINDEX INDEX dc_idx;
SELECT max(format) AS format_without_the_option FROM sift._test_col_formats('dc_idx'::regclass);
SELECT dc_check('option off');
SELECT dc_rows_scanned($$SELECT count(*) FROM dc WHERE s COLLATE "C" LIKE 'key 0%'$$) > 0 AS option_off_scans;
ALTER INDEX dc_idx SET (count_columns = 's');
SET sift.test_col_format_minor = 14;
REINDEX INDEX dc_idx;
SELECT max(format) AS format_under_setting_14 FROM sift._test_col_formats('dc_idx'::regclass);
SELECT dc_check('setting 14');
RESET sift.test_col_format_minor;
CREATE TABLE dcs (id int, s text) WITH (autovacuum_enabled = off);
INSERT INTO dcs SELECT g, 'k' || (g % 50) FROM generate_series(1, 5000) g;
CREATE INDEX dcs_idx ON dcs USING sift_col (id sift.col_int4_ops, s sift.col_text_ops) WITH (count_columns = 's');
SELECT max(format) AS format_of_few_strings FROM sift._test_col_formats('dcs_idx'::regclass);
SELECT count(*) FILTER (WHERE counted) AS counted_segments FROM sift._test_col_dict_count('dcs_idx'::regclass, 1, 'prefix', 'k1');
SELECT count(*) FROM dcs WHERE s COLLATE "C" LIKE 'k1%';

-- by default a text leaf whose dictionary is read in place (here a point directory asks for it) counts the rows of each string too, with counts of every size
-- (one row, a few, 300, >65,535: the blocks of 64 strings pack each as its excess over the block's least); count_columns = 'off' leaves them out
CREATE TABLE dk (id int, s text) WITH (autovacuum_enabled = off);
INSERT INTO dk SELECT g, 'a' || to_char(g % 200, 'FM000') FROM generate_series(1, 200) g;
INSERT INTO dk SELECT 1000 + g, 'b' || to_char(g % 20, 'FM000') FROM generate_series(1, 6000) g;
INSERT INTO dk SELECT 8000 + g, 'b' || to_char(19 + g, 'FM000') FROM generate_series(1, 180) g;
INSERT INTO dk SELECT 100000 + g, 'c' || to_char(g % 200, 'FM000') FROM generate_series(1, 800) g WHERE g % 200 < 40 OR g % 200 > 100;
-- >65535 rows on one key exercises 32-bit excess packing in 64-string blocks
INSERT INTO dk SELECT 200000 + g, 'd' || to_char(CASE WHEN g <= 65550 THEN 5 ELSE g % 100 END, 'FM000') FROM generate_series(1, 65600) g;
INSERT INTO dk SELECT 300000 + g, 'e' || to_char(g, 'FM00000') FROM generate_series(1, 1500) g;
-- order_array_columns is named: the formula weighs a text column by its distinct values, which ANALYZE estimates from a sample of 30,000 rows,
-- and below 1,000 it takes the column for one of ties; the test is about the dictionary counts and builds the index the formula builds for most samples
CREATE INDEX dk_idx ON dk USING sift_col (id sift.col_int4_ops, s sift.col_text_ops) WITH (point_tid_columns = 's', order_array_columns = 's', write_buffer_limit = 4096);
VACUUM dk;
SELECT max(format) >= 25 AS format_by_default_is_the_hashs_or_later FROM sift._test_col_formats('dk_idx'::regclass);
SELECT bool_and(counted) AS every_segment_counts FROM sift._test_col_dict_count('dk_idx'::regclass, 1, 'prefix', 'b');
CREATE FUNCTION dk_check() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	k text;
	t record;
	got bigint;
	want bigint;
	bad int := 0;
	n int := 0;
BEGIN
	FOR k IN VALUES ('a'), ('a199'), ('b'), ('b005'), ('b100'), ('c'), ('c039'), ('d'), ('d005'), ('e'), ('e01500'), ('f'), ('') LOOP
		FOR t IN SELECT * FROM (VALUES ('='), ('<'), ('<='), ('>'), ('>='), ('^')) v(op) LOOP
			EXECUTE format('SELECT count(*) FROM dk WHERE s COLLATE "C" %s %L', CASE t.op WHEN '^' THEN 'LIKE' ELSE t.op END, CASE t.op WHEN '^' THEN k || '%' ELSE k END) INTO got;
			EXECUTE format('SELECT count(*) FROM (SELECT s FROM dk OFFSET 0) x WHERE s COLLATE "C" %s %L', CASE t.op WHEN '^' THEN 'LIKE' ELSE t.op END, CASE t.op WHEN '^' THEN k || '%' ELSE k END) INTO want;
			n := n + 1;
			IF got IS DISTINCT FROM want THEN
				bad := bad + 1;
				RAISE NOTICE '% %: index %, heap %', t.op, k, got, want;
			END IF;
		END LOOP;
	END LOOP;
	RETURN n || ' counts, ' || bad || ' differ';
END $$;
SELECT dk_check();
SELECT dc_rows_scanned($$SELECT count(*) FROM dk WHERE s COLLATE "C" LIKE 'd0%'$$) AS prefix_rows_scanned;
SELECT sift.col_verify('dk_idx', true);
ALTER INDEX dk_idx SET (count_columns = 'off');
REINDEX INDEX dk_idx;
SELECT max(format) >= 25 AS format_with_count_columns_off_is_the_hashs_or_later FROM sift._test_col_formats('dk_idx'::regclass);
SELECT count(*) FILTER (WHERE counted) AS counted_segments FROM sift._test_col_dict_count('dk_idx'::regclass, 1, 'prefix', 'b');
SELECT dk_check();
DROP FUNCTION dk_check();
DROP TABLE dk;

-- the option takes text columns only
CREATE INDEX dc_bad ON dc USING sift_col (id sift.col_int4_ops, s sift.col_text_ops) WITH (count_columns = 'id');
CREATE INDEX dc_bad2 ON dc USING sift_col (id sift.col_int4_ops, s sift.col_text_ops) WITH (count_columns = 'nope');

DROP FUNCTION dc_check(text);
DROP FUNCTION dc_rows_scanned(text);
DROP TABLE dcs, dc;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
