#!/usr/bin/env bash
# tap: pooled
# Fast parity, size-reduction, and Format 2.0 backwards-compatibility gate for
# Format 2.1 SIFT_SMETA_L1_MEAS_ONLY (bit 21 = 0x200000):
#   1. Format 2.0 vs 2.1 gating & coexistence: 2.0 index keeps (flags & 0x200000) = 0
#      even after switching sift.format_version = '2.1', running DML, refresh, and VACUUM.
#   2. Substantial L1 byte reduction (l1_21 * 3 < l1_20) with identical L2 payload (l2_21 = l2_20).
#   3. Exact digest & check parity across fused parallel build, parallel rebuild, and serial rebuild.
#   4. Clean L2 query parity (Format 2.0 vs 2.1 vs SeqScan) across measures, single-dim,
#      2D rollups, DUAL_EXCL (filtered & unfiltered), and DISTINCT.
#   5. Heavy dead-row (> 2048) fallback in cube/delta.c: measure-only query followed immediately
#      by dim, 2D-rollup, monthly-dim, and DISTINCT queries (verifying live-cube cache isolation).
#   6. Heavy pair-edit (> 64 members) overlay fallback in cube/overlay.c: measure-only + dim + rollup.
#   7. Incremental refresh (append-only ndrop=0 and dirty-key pair edits + compaction) + VACUUM
#      parity, sift.check(idx, true) = 0, and pg_ls_tmpdir() = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 16
node_init l1m 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
min_parallel_table_scan_size = 0
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0"
node_start l1m || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock l1m)" -p "$(port l1m)" -U postgres -d "$(node_db l1m)" "$@"
}

sql l1m "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

t0=$SECONDS

# Fixture: 40,000 rows, 160 entities, 8 entity_groups, 6 months (UTC),
# ~3% soft-deleted (DUAL_EXCL), INT + TEXT + JSONB-shredded + ARR_FLAGS dims,
# 2D rollups, and 4 JSONB map measures.
psql_fresh <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) % 8) FROM generate_series(1, 160) e
UNION
SELECT e, 1 + ((e * 3) % 8) FROM generate_series(1, 160) e WHERE e % 4 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	excl_col timestamptz,
	dim_a int2 NOT NULL,
	dim_b text NOT NULL,
	metric_1 float8 NOT NULL,
	metric_2 int NOT NULL,
	dims jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 37) % 160),
	timestamptz '2024-01-01 00:00:00+00' + ((i % 180) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 33 = 0 THEN timestamptz '2024-12-31 00:00:00+00' ELSE NULL END,
	(i % 8)::int2,
	'cat_' || (i % 10)::text,
	((i % 40) + 1) * 0.5,
	(i % 97) + 1,
	jsonb_build_object(
		'tier', 't' || (i % 6)::text,
		'items', CASE i % 4
			WHEN 0 THEN '[{"tag":"alpha"}]'::jsonb
			WHEN 1 THEN '[{"tag":"beta"}]'::jsonb
			WHEN 2 THEN '[{"tag":"alpha"},{"tag":"gamma"}]'::jsonb
			ELSE '[]'::jsonb
		END
	),
	jsonb_build_object(
		'm0', ((i % 20) + 1) * 0.5,
		'm1', ((i % 16) + 1) * 0.25,
		'm2', ((i % 12) + 1) * 0.5,
		'm3', ((i % 10) + 1) * 0.25
	)
FROM generate_series(1, 40000) i;

VACUUM (FREEZE, ANALYZE) entity_groups, facts;
SQL

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
parse_kv() { sed -n "s/.* $1=\([0-9a-f]*\).*/\1/p" <<<" $2" | tail -n 1; }
parse_sec() { sed -n "s/.* $1:\([0-9]*\).*/\1/p" <<<" $2" | tail -n 1; }

# 1. Build identical tables/indexes under Format 2.0 and Format 2.1 and compare flags, L1/L2 sizes, and builds.
build_out=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '8MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';

-- Separate table copy for Format 2.0 so both indexes can be queried cleanly side-by-side.
CREATE TABLE facts_f20 (LIKE facts INCLUDING ALL) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO facts_f20 SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_f20;

SET sift.format_version = '2.0';
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_f20_idx ON facts_f20 USING sift_col (
	id, entity_id, event_date, excl_col, dim_a, dim_b, metric_1, metric_2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.tier text, dims.items[]{tag text}, metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

SET sift.format_version = '2.1';
CREATE INDEX facts_f21_idx ON facts USING sift_col (
	id, entity_id, event_date, excl_col, dim_a, dim_b, metric_1, metric_2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.tier text, dims.items[]{tag text}, metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

SELECT 'INFO20|' || sift._test_f2_scope_info('facts_f20_idx', 0);
SELECT 'INFO21|' || sift._test_f2_scope_info('facts_f21_idx', 0);
SELECT 'PACK20|' || bytes FROM sift.scope_stats('facts_f20_idx') WHERE scope_ord = 0;
SELECT 'PACK21|' || bytes FROM sift.scope_stats('facts_f21_idx') WHERE scope_ord = 0;

-- Build a parallel fused 2.1 index and compare fused vs parallel rebuild vs serial rebuild on the same index parts.
SET max_parallel_maintenance_workers = 2;
CREATE INDEX facts_f21_par_idx ON facts USING sift_col (
	id, entity_id, event_date, excl_col, dim_a, dim_b, metric_1, metric_2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.tier text, dims.items[]{tag text}, metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT 'DIG21_FUSED|' || sift._test_f2_scope_digest('facts_f21_par_idx', 0);
SET maintenance_work_mem = '32MB';
SELECT 'PAR_W|' || sift._test_f2_scope_rebuild('facts_f21_par_idx');
SELECT 'DIG21_PAR|' || sift._test_f2_scope_digest('facts_f21_par_idx', 0);
SET max_parallel_maintenance_workers = 0;
SELECT 'SER_W|' || sift._test_f2_scope_rebuild('facts_f21_par_idx');
SELECT 'DIG21_SER|' || sift._test_f2_scope_digest('facts_f21_par_idx', 0);
DROP INDEX facts_f21_par_idx;

SELECT 'CHK20|' || count(*) FROM sift.check('facts_f20_idx', true);
SELECT 'CHK21|' || count(*) FROM sift.check('facts_f21_idx', true);
SQL
) || bail "build comparison failed"

info20=$(parse_val INFO20 "$build_out")
info21=$(parse_val INFO21 "$build_out")
flags20=$(parse_kv flags "$info20")
flags21=$(parse_kv flags "$info21")
l1_20=$(parse_sec l1 "$info20")
l1_21=$(parse_sec l1 "$info21")
l2_20=$(parse_sec l2 "$info20")
l2_21=$(parse_sec l2 "$info21")
raw20=$(parse_kv bytes "$info20")
raw21=$(parse_kv bytes "$info21")
pack20=$(parse_val PACK20 "$build_out")
pack21=$(parse_val PACK21 "$build_out")
dig_fused=$(parse_val DIG21_FUSED "$build_out")
dig_par=$(parse_val DIG21_PAR "$build_out")
dig_ser=$(parse_val DIG21_SER "$build_out")
chk20=$(parse_val CHK20 "$build_out")
chk21=$(parse_val CHK21 "$build_out")

l1_meas_only=$((1 << 21))
f20_bit=$(psql_fresh -c "SELECT ((('x' || lpad('$flags20', 8, '0'))::bit(32)::int & $l1_meas_only) = 0)")
f21_bit=$(psql_fresh -c "SELECT ((('x' || lpad('$flags21', 8, '0'))::bit(32)::int & $l1_meas_only) <> 0)")
f21_dual=$(psql_fresh -c "SELECT ((('x' || lpad('$flags21', 8, '0'))::bit(32)::int & 16384) <> 0)")

diag "F2.0: flags=$flags20 raw=${raw20}B packed=${pack20}B l1=${l1_20}B l2=${l2_20}B"
diag "F2.1: flags=$flags21 raw=${raw21}B packed=${pack21}B l1=${l1_21}B l2=${l2_21}B (L1 reduction: $(( (l1_20 - l1_21) * 100 / (l1_20 > 0 ? l1_20 : 1) ))%, packed reduction: $(( (pack20 - pack21) * 100 / (pack20 > 0 ? pack20 : 1) ))%)"

check "Format 2.0 leaves SIFT_SMETA_L1_MEAS_ONLY clear (flags=$flags20)" test "$f20_bit" = "t"
check "Format 2.1 sets SIFT_SMETA_L1_MEAS_ONLY + DUAL_EXCL (flags=$flags21)" test "$f21_bit" = "t" -a "$f21_dual" = "t"
check "Format 2.1 L1 payload reduced >3x (l1_21=${l1_21}B * 3 < l1_20=${l1_20}B)" test "$((l1_21 * 3))" -lt "${l1_20:-0}"
check "Format 2.1 L2 payload identical to 2.0 (l2_21=${l2_21}B == l2_20=${l2_20}B)" test "${l2_21:-1}" -eq "${l2_20:-2}"
check "Format 2.1 packed scope smaller than 2.0 (pack21=${pack21}B < pack20=${pack20}B)" test "${pack21:-999999999}" -lt "${pack20:-0}"
check "Format 2.1 fused, parallel rebuild, and serial rebuild digests match ($dig_fused)" test "$dig_fused" = "$dig_par" -a "$dig_fused" = "$dig_ser"
check "sift.check(true) = 0 on both 2.0 ($chk20) and 2.1 ($chk21)" test "${chk20:-9}" -eq 0 -a "${chk21:-9}" -eq 0

# Helper: run a suite of OLAP queries against `facts` (Format 2.1) and verify exact parity vs SeqScan.
verify_parity() {
	local tbl=$1
	psql_fresh <<-SQL | sed -n 's/^PCHK|//p' | tail -n 1
		SET TimeZone = 'UTC';
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SET sift.enable_agg = on;
		SET sift.agg_force = on;
		CREATE TEMP TABLE _p (val text);
		DO \$\$
		DECLARE
			qs text[] := ARRAY[
				-- 1. Measure-only (uses compact L1 cubes when >2048 dead / >64 pair edits)
				'SELECT g.group_id, count(*) AS c, sum(f.metric_1) AS s1, sum(f.metric_2) AS s2, min(f.metric_2) AS mn, max(f.metric_2) AS mx, sum((f.metrics->>''m0'')::float8) AS sm0 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1',
				-- 2. Single-dim INT (must bypass measure-only L1 and NOT read measure-only cache)
				'SELECT f.dim_a, count(*) AS c, sum(f.metric_1) AS s1, sum((f.metrics->>''m1'')::float8) AS sm1 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 3. Single-dim dict-coded TEXT
				'SELECT f.dim_b, count(*) AS c, sum(f.metric_2) AS s2 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1 ORDER BY 1',
				-- 4. 2D rollup (dim_a x ARR_FLAGS)
				'SELECT f.dim_a, count(*) AS c, sum(f.metric_1) AS s1 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL AND jsonb_path_exists(f.dims, ''$.items[*] ? (@.tag == "alpha")'') GROUP BY 1 ORDER BY 1',
				-- 5. Monthly + dim (shredded JSONB text)
				'SELECT date_trunc(''month'', f.event_date) AS mo, f.dims->>''tier'' AS tier, count(*) AS c, sum(f.metric_1) AS s1 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1, 2 ORDER BY 1, 2',
				-- 6. Unfiltered DUAL_EXCL (Live + Excluded) with dim
				'SELECT f.dim_a, count(*) AS c, sum(f.metric_2) AS s2 FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1',
				-- 7. COUNT(DISTINCT)
				'SELECT g.group_id, count(*) AS c, count(DISTINCT f.entity_id) AS de, count(DISTINCT f.dim_b) AS db FROM ${tbl} f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.excl_col IS NULL GROUP BY 1'
			];
			i int;
			tot_diff bigint := 0;
			d bigint;
		BEGIN
			FOR i IN 1..array_length(qs, 1) LOOP
				EXECUTE 'CREATE TEMP TABLE _qa ON COMMIT DROP AS ' || qs[i];
				SET LOCAL sift.enable_agg = off;
				SET LOCAL sift.agg_force = off;
				SET LOCAL sift.enable_col_scan = off;
				SET LOCAL enable_indexscan = off;
				SET LOCAL enable_bitmapscan = off;
				SET LOCAL enable_indexonlyscan = off;
				EXECUTE 'CREATE TEMP TABLE _qb ON COMMIT DROP AS ' || qs[i];
				RESET sift.enable_agg;
				RESET sift.agg_force;
				RESET sift.enable_col_scan;
				RESET enable_indexscan;
				RESET enable_bitmapscan;
				RESET enable_indexonlyscan;
				SELECT (SELECT count(*) FROM (SELECT * FROM _qa EXCEPT ALL SELECT * FROM _qb) x)
				     + (SELECT count(*) FROM (SELECT * FROM _qb EXCEPT ALL SELECT * FROM _qa) y) INTO d;
				tot_diff := tot_diff + d;
				DROP TABLE _qa;
				DROP TABLE _qb;
			END LOOP;
			INSERT INTO _p VALUES (tot_diff::text);
		END \$\$;
		SELECT 'PCHK|' || val FROM _p;
	SQL
}

# 2. Clean L2 query parity on both Format 2.0 and Format 2.1.
d_clean20=$(verify_parity facts_f20) || bail "clean 2.0 parity failed"
d_clean21=$(verify_parity facts) || bail "clean 2.1 parity failed"
check "clean L2 query parity: 2.0 diff=$d_clean20, 2.1 diff=$d_clean21" test "${d_clean20:-9}" -eq 0 -a "${d_clean21:-9}" -eq 0

# 3. Heavy dead-row (> 2048) fallback in cube/delta.c + live-cube cache isolation.
psql_fresh <<'SQL' >/dev/null || bail "heavy delete failed"
SET TimeZone = 'UTC';
DELETE FROM facts
WHERE entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id = 1)
  AND id % 2 = 0;
VACUUM facts;
SQL
d_dead=$(verify_parity facts) || bail "heavy dead-row parity failed"
check "heavy dead-row (>2048) fallback + cache isolation parity: diff=$d_dead" test "${d_dead:-9}" -eq 0

# 4. Heavy pair-edit (> 64 members) overlay fallback in cube/overlay.c.
psql_fresh <<'SQL' >/dev/null || bail "heavy pair edit failed"
SET TimeZone = 'UTC';
INSERT INTO entity_groups
SELECT e, 1 FROM generate_series(1, 160) e
WHERE NOT EXISTS (SELECT 1 FROM entity_groups g WHERE g.entity_id = e AND g.group_id = 1)
LIMIT 70;
SQL
d_pair=$(verify_parity facts) || bail "heavy pair-edit parity failed"
check "heavy pair-edit (>64 members) overlay fallback parity: diff=$d_pair" test "${d_pair:-9}" -eq 0

# 5. Incremental refresh on dirty keys (pair edits) + append-only inserts + compaction + VACUUM.
ref_out=$(psql_fresh <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.format_version = '2.1';

-- Dirty-key incremental refresh (pair edits + prior dead rows).
SELECT 'REF1|' || sift._test_f2_scope_refresh('facts_f21_idx');
SELECT 'INFO_REF1|' || sift._test_f2_scope_info('facts_f21_idx', 0);

-- Append-only rows for group 2 (exercises ndrop=0 L2 merge on incremental refresh).
INSERT INTO facts
SELECT
	50000 + i,
	2 + ((i % 10) * 8),
	timestamptz '2024-07-01 00:00:00+00' + ((i % 25) * interval '1 day'),
	CASE WHEN i % 25 = 0 THEN timestamptz '2024-12-31 00:00:00+00' ELSE NULL END,
	(i % 8)::int2,
	'cat_' || (i % 10)::text,
	((i % 30) + 1) * 0.5,
	(i % 50) + 1,
	jsonb_build_object('tier', 't' || (i % 6)::text, 'items', '[{"tag":"alpha"}]'::jsonb),
	jsonb_build_object('m0', 2.5, 'm1', 1.25, 'm2', 3.0, 'm3', 0.75)
FROM generate_series(1, 1200) i;

-- Compact parts of facts_f21_idx and refresh again.
VACUUM facts;
SELECT 'REF2|' || sift._test_f2_scope_refresh('facts_f21_idx');
SELECT 'INFO_REF2|' || sift._test_f2_scope_info('facts_f21_idx', 0);
SELECT 'CHK_REF2|' || count(*) FROM sift.check('facts_f21_idx', true);

-- Format 2.0 backwards compatibility: DML + refresh + VACUUM under session format_version='2.1' MUST keep 2.0!
INSERT INTO facts_f20
SELECT * FROM facts WHERE id BETWEEN 50001 AND 50200;
DELETE FROM facts_f20 WHERE id BETWEEN 1 AND 50;
VACUUM facts_f20;
SELECT 'REF20|' || sift._test_f2_scope_refresh('facts_f20_idx');
SELECT 'INFO20_POST|' || sift._test_f2_scope_info('facts_f20_idx', 0);
SELECT 'CHK20_POST|' || count(*) FROM sift.check('facts_f20_idx', true);
SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
SQL
) || bail "refresh/vacuum step failed"

info_ref2=$(parse_val INFO_REF2 "$ref_out")
info20_post=$(parse_val INFO20_POST "$ref_out")
flags_ref2=$(parse_kv flags "$info_ref2")
flags20_post=$(parse_kv flags "$info20_post")
chk_ref2=$(parse_val CHK_REF2 "$ref_out")
chk20_post=$(parse_val CHK20_POST "$ref_out")
tmpdir_cnt=$(parse_val TMPDIR "$ref_out")

f21_ref_bit=$(psql_fresh -c "SELECT ((('x' || lpad('$flags_ref2', 8, '0'))::bit(32)::int & $l1_meas_only) <> 0)")
f20_post_bit=$(psql_fresh -c "SELECT ((('x' || lpad('$flags20_post', 8, '0'))::bit(32)::int & $l1_meas_only) = 0)")

d_post21=$(verify_parity facts) || bail "post-refresh 2.1 parity failed"
d_post20=$(verify_parity facts_f20) || bail "post-refresh 2.0 parity failed"

check "Format 2.1 preserves SIFT_SMETA_L1_MEAS_ONLY across refresh & VACUUM (flags=$flags_ref2)" test "$f21_ref_bit" = "t"
check "Format 2.0 stays Format 2.0 after DML/VACUUM/refresh under 2.1 GUC (flags=$flags20_post)" test "$f20_post_bit" = "t"
check "post-refresh & VACUUM parity: 2.1 diff=$d_post21, 2.0 diff=$d_post20" test "${d_post21:-9}" -eq 0 -a "${d_post20:-9}" -eq 0
check "sift.check(true) = 0 after refresh/VACUUM (2.1=$chk_ref2, 2.0=$chk20_post) and tmpdir=$tmpdir_cnt" \
	test "${chk_ref2:-9}" -eq 0 -a "${chk20_post:-9}" -eq 0 -a "${tmpdir_cnt:-9}" -eq 0

sql l1m "DROP TABLE facts, facts_f20, entity_groups" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log l1m) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "total runtime under 60s budget (elapsed=$((SECONDS - t0))s)" test $((SECONDS - t0)) -lt 60

finish
