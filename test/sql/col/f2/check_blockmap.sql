-- sift.check names the owner of every block below the high-water mark: a block that a live part and a free list both name, and one that nothing names, are problems; and the sections of a part
-- (SEC_POINT, SEC_PREAGG), its deletion vector, its column delta chain and its micro-slab are read, not trusted.
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.test_create_format1 = off;
CREATE FUNCTION dec_own(regclass, int) RETURNS void AS '$libdir/pg_sift', 'sift_test_dec_own' LANGUAGE C STRICT;
CREATE FUNCTION dec_damage(regclass, int) RETURNS void AS '$libdir/pg_sift', 'sift_test_dec_damage' LANGUAGE C STRICT;
CREATE FUNCTION dec_section(regclass, int) RETURNS void AS '$libdir/pg_sift', 'sift_test_dec_section' LANGUAGE C STRICT;
CREATE FUNCTION problems(regclass, text) RETURNS text LANGUAGE sql AS $$
	SELECT count(*) || ' ' || coalesce(bool_or(detail LIKE $2)::text, 'none') FROM sift.check($1) $$;

CREATE TABLE ix (id int, v text);
INSERT INTO ix SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX ix_idx ON ix USING sift_col (id, v);
CREATE TABLE tb (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tb SELECT i, i * 7 FROM generate_series(1, 20000) i;

-- a healthy index and a healthy table have one owner for every block
SELECT problems('ix_idx', '%'), problems('tb', '%');

-- a live part whose extent is also free
SELECT dec_own('ix_idx', 0);
SELECT problems('ix_idx', '%is named twice%');
SELECT dec_own('tb', 0);
SELECT problems('tb', '%is named twice%');

-- an extent that was allocated and that nothing names, once the first check of this server swept what a crash could have left
CREATE TABLE ix2 (id int, v text);
INSERT INTO ix2 SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX ix2_idx ON ix2 USING sift_col (id, v);
CREATE TABLE tb2 (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO tb2 SELECT i, i * 7 FROM generate_series(1, 20000) i;
SELECT problems('ix2_idx', '%'), problems('tb2', '%');
SELECT dec_own('ix2_idx', 1);
SELECT problems('ix2_idx', '%named by no part%');
SELECT dec_own('tb2', 1);
SELECT problems('tb2', '%named by no part%');

-- a point directory whose buckets end past its entries, and one that names a granule the part does not have
CREATE TABLE sp0 (id int, v text);
INSERT INTO sp0 SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX sp0_idx ON sp0 USING sift_col (id, v);
CREATE TABLE sp1 (id int, v text);
INSERT INTO sp1 SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX sp1_idx ON sp1 USING sift_col (id, v);
SELECT problems('sp0_idx', '%point%');
SELECT dec_section('sp0_idx', 0);
SELECT problems('sp0_idx', '%point%');
SELECT dec_section('sp1_idx', 1);
SELECT problems('sp1_idx', '%point%');

-- pre-aggregates shorter than the first cell of each granule, and ones that count cells the section does not hold
CREATE TABLE sa0 (id int, v text);
INSERT INTO sa0 SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX sa0_idx ON sa0 USING sift_col (id, v);
CREATE TABLE sa1 (id int, v text);
INSERT INTO sa1 SELECT i, md5(i::text) FROM generate_series(1, 200) i;
CREATE INDEX sa1_idx ON sa1 USING sift_col (id, v);
SELECT dec_section('sa0_idx', 2);
SELECT problems('sa0_idx', '%pre-aggregate%');
SELECT dec_section('sa1_idx', 3);
SELECT problems('sa1_idx', '%pre-aggregate%');

-- a deletion vector with a byte changed
CREATE TABLE dv (id int, v text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dv SELECT i, repeat(md5(i::text), 4) FROM generate_series(1, 20000) i;
DELETE FROM dv WHERE id > 1000;
SELECT problems('dv', '%');
SELECT dec_damage('dv', 1);
SELECT problems('dv', '%deletion vector%');

-- a column delta page with a byte changed
CREATE TABLE cd (id int PRIMARY KEY, bal int, note text) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO cd SELECT i, 0, 'x' FROM generate_series(1, 2000) i;
UPDATE cd SET bal = 1 WHERE id % 3 = 0;
SELECT problems('cd', '%');
SELECT dec_damage('cd', 0);
SELECT problems('cd', '%');

-- a batch of the micro-slab that claims rows it does not hold, and one cut short, are damage and not an overrun
CREATE TABLE sl0 (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sl0 SELECT i, i * 7 FROM generate_series(1, 50) i;
CREATE TABLE sl1 (id int, n bigint) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sl1 SELECT i, i * 7 FROM generate_series(1, 50) i;
SELECT dec_damage('sl0', 2);
SELECT count(*) FROM sl0;
SELECT dec_damage('sl1', 3);
SELECT count(*) FROM sl1;


-- One walk of the blocks of a relation, one walk of the base manifest for the deletion vectors of all the packed parts of a pre-aggregate, a base directory read for each of
-- them, and the partitions of a base checked by parallel workers beside the leader; each of the three kinds of damage is still found
CREATE FUNCTION walks(regclass) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	found text;
BEGIN
	PERFORM set_config(g, '0', false) FROM unnest('{sift.test_check_owner_walks, sift.test_check_base_walks, sift.test_check_base_dirs, sift.test_par_workers}'::text[]) g;
	found := problems($1, '%');
	RETURN found || ' owner_walks=' || current_setting('sift.test_check_owner_walks') || ' base_manifest_walks=' || current_setting('sift.test_check_base_walks') ||
		' directories_read=' || current_setting('sift.test_check_base_dirs') || ' workers_launched>0=' || (current_setting('sift.test_par_workers')::int > 0);
END $$;
CREATE FUNCTION check_key_counts(regclass) RETURNS text AS '$libdir/pg_sift', 'sift_test_f2_check_keys' LANGUAGE C STRICT;
CREATE FUNCTION check_rewrite(regclass, int, int) RETURNS text AS '$libdir/pg_sift', 'sift_test_check_rewrite' LANGUAGE C STRICT;
CREATE FUNCTION check_legacy_delvec(regclass, int, bool DEFAULT false) RETURNS void AS '$libdir/pg_sift', 'sift_test_check_legacy_delvec' LANGUAGE C STRICT;
\pset format unaligned
\pset tuples_only on
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '2MB';
SET max_parallel_maintenance_workers = 0;
CREATE TABLE pf (id int, day date, k int, v int) WITH (autovacuum_enabled = off);
INSERT INTO pf SELECT i, DATE '2025-01-01' + (i - 1) / 256, i % 17, i * 3 FROM generate_series(1, 2048) i;
VACUUM (FREEZE) pf;
CREATE INDEX pf_base ON pf USING sift_col (day, id, k, v) WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');
DELETE FROM pf WHERE id % 256 IN (1, 2);
SELECT sift.maintain('pf_base') IS NOT NULL;
VACUUM (FREEZE) pf;
CREATE INDEX pf_rollup ON pf USING sift_preagg (k) INCLUDE (v) WITH (base = 'pf_base', granularity = 'granule', refresh = 'manual');
SELECT 'referenced_generations=' || count(*) FROM sift.parts('pf_base') WHERE level > 0;
SELECT check_key_counts('pf_base') AS serial_keys \gset
SET sift.test_limits = 'f2_granule_rows=64,check_key_units=4';
SET max_parallel_maintenance_workers = 2;
SELECT walks('pf_base');
SELECT check_key_counts('pf_base') = :'serial_keys' AS all_keys_checked;
SELECT walks('pf_rollup');
SELECT check_legacy_delvec('pf_rollup', 100, true);
SELECT problems('pf_rollup', '%lists a dead row out of order or out of range%');
SELECT check_rewrite('pf_base', 4, 0) IS NOT NULL;
SELECT problems('pf_base', '%key marks%');
SELECT dec_own('pf_base', 0);
SELECT problems('pf_base', '%is named twice%');
RESET max_parallel_maintenance_workers;
RESET maintenance_work_mem;
RESET sift.test_limits;
\pset format aligned
\pset tuples_only off

DROP TABLE ix, tb, ix2, tb2, sp0, sp1, sa0, sa1, dv, cd, sl0, sl1, pf;
DROP FUNCTION walks(regclass), check_key_counts(regclass), check_rewrite(regclass, int, int), check_legacy_delvec(regclass, int, bool), problems(regclass, text), dec_own(regclass, int), dec_damage(regclass, int), dec_section(regclass, int);
