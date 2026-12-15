-- PAG2 wire compatibility: legacy v2..v4 (88 B SiftPreaggCubeDescV2 + 48 B SiftPreaggGroupHdrV2
-- with uint8 dim_null_mask) read cleanly on v5..v7 binaries for both inline sift_col and standalone
-- sift_preagg indexes, verify cleanly with sift.check, produce zero quarantine rows, match heap
-- via EXCEPT ALL, and upgrade cleanly to widened v5..v7 (supporting >4 dims and >8 measures) on REINDEX.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION pag2_rewrite(regclass, int, int) RETURNS text
	AS '$libdir/pg_sift', 'sift_test_check_rewrite' LANGUAGE C STRICT;

CREATE FUNCTION pag2_except_cnt(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	diff_ab bigint;
	diff_ba bigint;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE _pag2_idx ON COMMIT DROP AS %s', q);

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _pag2_heap ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_ab FROM (SELECT * FROM _pag2_idx EXCEPT ALL SELECT * FROM _pag2_heap) x;
	SELECT count(*) INTO diff_ba FROM (SELECT * FROM _pag2_heap EXCEPT ALL SELECT * FROM _pag2_idx) x;
	DROP TABLE _pag2_idx, _pag2_heap;
	RETURN diff_ab + diff_ba;
END $$;

CREATE TABLE pag2_facts (
	id int PRIMARY KEY,
	d1 int,
	d2 int,
	d3 int NOT NULL,
	d4 int NOT NULL,
	d5 int NOT NULL,
	m1 int NOT NULL,
	m2 int NOT NULL,
	m3 int NOT NULL,
	m4 int NOT NULL,
	m5 int NOT NULL,
	m6 int NOT NULL,
	m7 int NOT NULL,
	m8 int NOT NULL,
	m9 int NOT NULL,
	k1 int NOT NULL
);

INSERT INTO pag2_facts
SELECT
	i,
	CASE WHEN i % 17 = 0 THEN NULL ELSE i % 5 END,
	CASE WHEN i % 23 = 0 THEN NULL ELSE i % 4 END,
	i % 3,
	i % 4,
	i % 2,
	(i * 7) % 100,
	(i * 11) % 200,
	(i * 13) % 50,
	(i * 17) % 60,
	(i * 19) % 70,
	(i * 23) % 80,
	(i * 29) % 90,
	(i * 31) % 110,
	(i * 37) % 120,
	i % 19
FROM generate_series(1, 10000) i;

-- 1. Inline sift_col preagg: build (v5+), downgrade on-disk SEC_PREAGG to legacy v2..v4, verify & aggregate
CREATE INDEX pag2_facts_col ON pag2_facts USING sift_col (id, d1, d2, m1, m2, k1)
	WITH (preagg = 'cube(d1, d2: m1, m2; distinct(k1))');

SELECT pag2_rewrite('pag2_facts_col', 8, 1) AS col_ver_initial;
SELECT pag2_rewrite('pag2_facts_col', 8, 0) AS col_downgraded;
SELECT pag2_rewrite('pag2_facts_col', 8, 1) AS col_ver_legacy;

SELECT count(*) AS col_check_problems FROM sift.check('pag2_facts_col');
SELECT count(*) AS quarantine_before_inline FROM sift.quarantine;

SELECT pag2_except_cnt(
	'SELECT d1, d2, count(*) AS cnt, sum(m1) AS s1, min(m1) AS mn1, max(m1) AS mx1, sum(m2) AS s2, count(DISTINCT k1) AS dk1 FROM pag2_facts GROUP BY d1, d2'
) AS legacy_inline_diff;

-- Single-dimension NULL-group rollup on legacy uint8 -> uint16 dim_null_mask
SELECT pag2_except_cnt(
	'SELECT d1, count(*) AS cnt, sum(m1) AS s1 FROM pag2_facts WHERE d2 IS NULL GROUP BY d1'
) AS legacy_null_dim_diff;

SELECT count(*) AS quarantine_after_inline FROM sift.quarantine;

-- 2. Standalone sift_preagg: build (v5+), downgrade on-disk SEC_PREAGG to legacy v2..v4, verify & aggregate
CREATE INDEX pag2_facts_pa ON pag2_facts USING sift_preagg (d1, d2) INCLUDE (m1, m2, k1);

SELECT pag2_rewrite('pag2_facts_pa', 8, 1) AS pa_ver_initial;
SELECT pag2_rewrite('pag2_facts_pa', 8, 0) AS pa_downgraded;
SELECT pag2_rewrite('pag2_facts_pa', 8, 1) AS pa_ver_legacy;

SELECT count(*) AS pa_check_problems FROM sift.check('pag2_facts_pa');
SELECT pag2_except_cnt(
	'SELECT d1, d2, count(*) AS cnt, sum(m1) AS s1, min(m1) AS mn1, max(m1) AS mx1, sum(m2) AS s2, count(DISTINCT k1) AS dk1 FROM pag2_facts GROUP BY d1, d2'
) AS legacy_standalone_diff;
SELECT count(*) AS quarantine_after_standalone FROM sift.quarantine;

-- 3. REINDEX upgrades both indexes cleanly to widened PAG2 v5+
REINDEX INDEX pag2_facts_col;
REINDEX INDEX pag2_facts_pa;

SELECT pag2_rewrite('pag2_facts_col', 8, 1) AS col_ver_upgraded,
       pag2_rewrite('pag2_facts_pa', 8, 1) AS pa_ver_upgraded;
SELECT count(*) AS col_check_after_reindex FROM sift.check('pag2_facts_col');
SELECT count(*) AS pa_check_after_reindex FROM sift.check('pag2_facts_pa');
SELECT pag2_except_cnt(
	'SELECT d1, d2, count(*) AS cnt, sum(m1) AS s1, sum(m2) AS s2, count(DISTINCT k1) AS dk1 FROM pag2_facts GROUP BY d1, d2'
) AS upgraded_diff;

-- 4. Widened v5+ index with >4 dims (5 dims) and >8 measures (9 measures)
DROP INDEX pag2_facts_pa;
DROP INDEX pag2_facts_col;
CREATE INDEX pag2_facts_wide ON pag2_facts USING sift_col (id, d1, d2, d3, d4, d5, m1, m2, m3, m4, m5, m6, m7, m8, m9)
	WITH (preagg = 'cube(d1, d2, d3, d4, d5: m1, m2, m3, m4, m5, m6, m7, m8, m9)');

SELECT pag2_rewrite('pag2_facts_wide', 8, 1) AS wide_ver;
SELECT count(*) AS wide_check_problems FROM sift.check('pag2_facts_wide');
SELECT pag2_except_cnt(
	'SELECT d1, d2, d3, d4, d5, count(*) AS cnt, sum(m1) AS s1, sum(m5) AS s5, sum(m9) AS s9 FROM pag2_facts GROUP BY d1, d2, d3, d4, d5'
) AS wide_diff;
SELECT count(*) AS quarantine_final FROM sift.quarantine;

DROP TABLE pag2_facts;
DROP FUNCTION pag2_except_cnt(text);
DROP FUNCTION pag2_rewrite(regclass, int, int);
DROP EXTENSION pg_sift CASCADE;
