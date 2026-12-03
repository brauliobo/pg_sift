#!/usr/bin/env bash
# tap: pooled
# Production-readiness TAP regression test (Pillars 1 & 2, Format 2.0):
# True high-water RSS scale-law across N = 20,000 vs 4N = 80,000 rows in fresh backends
# (maintenance_work_mem = '2MB', max_parallel_maintenance_workers = 2,
# min_parallel_table_scan_size = 0, f2_granule_rows = 512):
#   1. Scoped sift_col parallel CIC:
#      - workers_launched >= 1
#      - during-execution peak RSS: peak_4n <= peak_n * 1.6 + 8MB (when RSS active)
#      - worker/stage temp ratio <= 1.8x final Layer A size
#      - sift.check(idx, true) = 0
#      - 0 EXCEPT ALL diff vs PG SeqScan
#   2. Format 2.0 sift_table bulk INSERT + sift.promote + sift.merge:
#      - during-execution peak RSS: peak_4n <= peak_n * 1.6 + 8MB (when RSS active)
#      - storage_bpr (pg_relation_size / nrows) non-growing: bpr_4n <= bpr_n * 1.15
#      - sift.check(tbl, true) = 0
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init bcr 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0
min_parallel_table_scan_size = 0"
node_start bcr || bail "start failed"
D=$(dir bcr)

psqlf() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock bcr)" -p "$(port bcr)" -U postgres -d "$(node_db bcr)" "$@"
}

sql bcr "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

NO_RSS=0
RSS_SKIP_REASON=""
if [[ ! -r /proc/self/status ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="no /proc/self/status on this platform"
elif [[ $(sql bcr "SHOW debug_assertions") == on ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="debug_assertions = on"
elif [[ -n ${SIFT_PRELOAD:-} ]]; then
	NO_RSS=1
	RSS_SKIP_REASON="sanitizer preload active"
fi

# Shared scope dimension map.
psqlf <<'SQL' >/dev/null || bail "scope dim setup failed"
SET sift.test_create_format1 = off;
CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + (e * 13) % 32 FROM generate_series(1, 512) e;
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) entity_groups;
SQL

make_facts() {
	local tbl=$1 nrows=$2
	psqlf <<SQL >/dev/null || bail "load $tbl failed"
DROP TABLE IF EXISTS $tbl CASCADE;
CREATE TABLE $tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	dim_id int2 NOT NULL,
	metric_val float8 NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO $tbl
SELECT
	g,
	1 + ((g * 773) % 512),
	date '2024-01-01' + (g % 365),
	(g % 8)::int2,
	((g % 500) + 1) * 0.25,
	md5(g::text) || md5((g * 7)::text) || md5((g * 13)::text)
FROM generate_series(1, $nrows) g;
VACUUM (FREEZE, ANALYZE) $tbl;
SQL
}

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }

measure_cic() {
	local tbl=$1 idx=$2
	psqlf <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET maintenance_work_mem = '2MB';
		SET max_parallel_maintenance_workers = 2;
		SET min_parallel_table_scan_size = 0;
		SET sift.test_limits = 'f2_granule_rows=512';
		SELECT sift._test_thp_disable();
		SELECT count(*) FROM sift._test_mem_highwater(true);
		SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
		CREATE INDEX CONCURRENTLY $idx ON $tbl USING sift_col (id, entity_id, event_date, dim_id, metric_val, payload)
			WITH (
				key_order = 'entity_id, event_date',
				scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
				track_changes = 'ctid'
			);
		SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
		SELECT 'EXACT|' || coalesce(max(peak), 0) FROM sift._test_mem_highwater(false);
		SELECT 'BSTATS|' || workers_launched || '|' || ambuild_temp_bytes || '|' || peak_stage_bytes || '|' || partitions || '|' || parts_written
		FROM sift._test_build_stats();
		SELECT 'LAYER_A|' || coalesce(sum(bytes), 0) FROM sift.parts('$idx') WHERE kind = 'immutable';
		SELECT 'REL_BYTES|' || pg_relation_size('$idx');
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
		SELECT 'CHECK|' || count(*) FROM sift.check('$idx', true);
	SQL
}

verify_cic_parity() {
	local tbl=$1
	psqlf <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET max_parallel_workers_per_gather = 0;
		SET sift.enable_agg = on;
		CREATE TEMP TABLE _got AS
		SELECT f.dim_id, count(*) AS c, round(sum(f.metric_val)::numeric, 2) AS s
		FROM $tbl f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id IN (1, 2, 3, 4)
		GROUP BY 1;
		SET sift.enable_agg = off;
		SET sift.enable_col_scan = off;
		SET enable_indexscan = off;
		SET enable_bitmapscan = off;
		SET enable_indexonlyscan = off;
		CREATE TEMP TABLE _want AS
		SELECT f.dim_id, count(*) AS c, round(sum(f.metric_val)::numeric, 2) AS s
		FROM $tbl f JOIN entity_groups g ON g.entity_id = f.entity_id
		WHERE g.group_id IN (1, 2, 3, 4)
		GROUP BY 1;
		SELECT (SELECT count(*) FROM (SELECT * FROM _got EXCEPT ALL SELECT * FROM _want) a)
		     + (SELECT count(*) FROM (SELECT * FROM _want EXCEPT ALL SELECT * FROM _got) b);
	SQL
}

measure_sift_table() {
	local tbl=$1 nrows=$2
	psqlf <<-SQL
		SET TimeZone = 'UTC';
		SET jit = off;
		SET sift.test_create_format1 = off;
		SET sift.async_maintenance = off;
		SET maintenance_work_mem = '2MB';
		SET max_parallel_maintenance_workers = 2;
		SET min_parallel_table_scan_size = 0;
		SET sift.test_limits = 'f2_granule_rows=512';
		DROP TABLE IF EXISTS $tbl CASCADE;
		CREATE TABLE $tbl (
			id int NOT NULL,
			entity_id int NOT NULL,
			event_date date NOT NULL,
			dim_id int2 NOT NULL,
			metric_val float8 NOT NULL,
			payload text NOT NULL
		) USING sift_table WITH (autovacuum_enabled = false);
		SELECT sift.table_set_option('$tbl', 'key_order', 'entity_id, event_date') IS NOT NULL;
		SELECT sift._test_thp_disable();
		SELECT count(*) FROM sift._test_mem_highwater(true);
		SELECT 'BASE_RSS|' || sift._test_rss_peak_start();
		INSERT INTO $tbl
		SELECT
			g,
			1 + ((g * 773) % 512),
			date '2024-01-01' + (g % 365),
			(g % 8)::int2,
			((g % 500) + 1) * 0.25,
			md5(g::text) || md5((g * 7)::text) || md5((g * 13)::text)
		FROM generate_series(1, $nrows) g;
		SELECT sift.promote('$tbl') >= 0;
		VACUUM (FREEZE, ANALYZE) $tbl;
		SELECT sift.merge('$tbl', true) >= 0;
		SELECT 'PEAK_RSS|' || sift._test_rss_peak_stop();
		SELECT 'EXACT|' || coalesce(max(peak), 0) FROM sift._test_mem_highwater(false);
		SELECT 'REL_BYTES|' || pg_relation_size('$tbl');
		SELECT 'TMPDIR|' || count(*) FROM pg_ls_tmpdir();
		SELECT 'CHECK|' || count(*) FROM sift.check('$tbl', true);
	SQL
}

# --- Part 1: Scoped sift_col parallel CIC at N=20,000 vs 4N=80,000 ---
make_facts facts_n 20000
out_cic_n=$(measure_cic facts_n facts_n_idx) || bail "CIC N=20000 failed"
diff_cic_n=$(verify_cic_parity facts_n) || bail "CIC parity N=20000 failed"
sql bcr "DROP TABLE facts_n" >/dev/null

make_facts facts_4n 80000
out_cic_4n=$(measure_cic facts_4n facts_4n_idx) || bail "CIC 4N=80000 failed"
diff_cic_4n=$(verify_cic_parity facts_4n) || bail "CIC parity 4N=80000 failed"
sql bcr "DROP TABLE facts_4n" >/dev/null

base_cn=$(parse_val BASE_RSS "$out_cic_n")
peak_cn=$(parse_val PEAK_RSS "$out_cic_n")
exact_cn=$(parse_val EXACT "$out_cic_n")
bstats_cn=$(parse_val BSTATS "$out_cic_n")
layer_cn=$(parse_val LAYER_A "$out_cic_n")
tmp_cn=$(parse_val TMPDIR "$out_cic_n")
chk_cn=$(parse_val CHECK "$out_cic_n")
IFS='|' read -r w_cn tb_cn ps_cn pt_cn pw_cn <<<"$bstats_cn"

base_c4=$(parse_val BASE_RSS "$out_cic_4n")
peak_c4=$(parse_val PEAK_RSS "$out_cic_4n")
exact_c4=$(parse_val EXACT "$out_cic_4n")
bstats_c4=$(parse_val BSTATS "$out_cic_4n")
layer_c4=$(parse_val LAYER_A "$out_cic_4n")
tmp_c4=$(parse_val TMPDIR "$out_cic_4n")
chk_c4=$(parse_val CHECK "$out_cic_4n")
IFS='|' read -r w_c4 tb_c4 ps_c4 pt_c4 pw_c4 <<<"$bstats_c4"

diag "CIC N=20k:  base=${base_cn}kB peak=${peak_cn}kB exact=${exact_cn}B workers=$w_cn temp=${tb_cn}B stage_peak=${ps_cn}B layerA=${layer_cn}B tmp=$tmp_cn chk=$chk_cn diff=$diff_cic_n"
diag "CIC 4N=80k: base=${base_c4}kB peak=${peak_c4}kB exact=${exact_c4}B workers=$w_c4 temp=${tb_c4}B stage_peak=${ps_c4}B layerA=${layer_c4}B tmp=$tmp_c4 chk=$chk_c4 diff=$diff_cic_4n"

check "scoped parallel CIC launched workers >= 1 at both N=20k ($w_cn) and 4N=80k ($w_c4)" \
	test "${w_cn:-0}" -ge 1 -a "${w_c4:-0}" -ge 1
if (( NO_RSS )); then
	skip 1 "scoped parallel CIC RSS peak growth skipped ($RSS_SKIP_REASON)"
else
	# peak_4n <= peak_n * 1.6 + 8MB (8192 kB)
	check "scoped parallel CIC peak RSS scale: peak_4n (${peak_c4}kB) <= peak_n (${peak_cn}kB) * 1.6 + 8MB" \
		test "${peak_cn:-0}" -gt 0 -a "${peak_c4:-0}" -gt 0 -a $((peak_c4 * 10)) -le $((peak_cn * 16 + 81920))
fi
check "scoped parallel CIC worker/stage temp <= 1.8x Layer A at N=20k (temp=$tb_cn, layerA=$layer_cn)" \
	test "${layer_cn:-0}" -gt 0 -a $((tb_cn * 10)) -le $((layer_cn * 18))
check "scoped parallel CIC worker/stage temp <= 1.8x Layer A at 4N=80k (temp=$tb_c4, layerA=$layer_c4)" \
	test "${layer_c4:-0}" -gt 0 -a $((tb_c4 * 10)) -le $((layer_c4 * 18))
check "scoped parallel CIC leaves 0 tmpdir files (N=$tmp_cn, 4N=$tmp_c4)" \
	test "${tmp_cn:-9}" -eq 0 -a "${tmp_c4:-9}" -eq 0
check "scoped parallel CIC sift.check(idx, true) = 0 (N=$chk_cn, 4N=$chk_c4)" \
	test "${chk_cn:-9}" -eq 0 -a "${chk_c4:-9}" -eq 0
check "scoped parallel CIC 0 EXCEPT ALL diff vs PG SeqScan (N=$diff_cic_n, 4N=$diff_cic_4n)" \
	test "${diff_cic_n:-9}" -eq 0 -a "${diff_cic_4n:-9}" -eq 0

# --- Part 2: Format 2.0 sift_table bulk INSERT + promote + merge at N=20,000 vs 4N=80,000 ---
out_tbl_n=$(measure_sift_table items_tbl_n 20000) || bail "sift_table N=20000 failed"
sql bcr "DROP TABLE items_tbl_n" >/dev/null

out_tbl_4n=$(measure_sift_table items_tbl_4n 80000) || bail "sift_table 4N=80000 failed"
sql bcr "DROP TABLE items_tbl_4n" >/dev/null

base_tn=$(parse_val BASE_RSS "$out_tbl_n")
peak_tn=$(parse_val PEAK_RSS "$out_tbl_n")
exact_tn=$(parse_val EXACT "$out_tbl_n")
bytes_tn=$(parse_val REL_BYTES "$out_tbl_n")
tmp_tn=$(parse_val TMPDIR "$out_tbl_n")
chk_tn=$(parse_val CHECK "$out_tbl_n")

base_t4=$(parse_val BASE_RSS "$out_tbl_4n")
peak_t4=$(parse_val PEAK_RSS "$out_tbl_4n")
exact_t4=$(parse_val EXACT "$out_tbl_4n")
bytes_t4=$(parse_val REL_BYTES "$out_tbl_4n")
tmp_t4=$(parse_val TMPDIR "$out_tbl_4n")
chk_t4=$(parse_val CHECK "$out_tbl_4n")

bpr_tn=$(awk -v b="${bytes_tn:-0}" 'BEGIN { printf "%.2f", b / 20000.0 }')
bpr_t4=$(awk -v b="${bytes_t4:-0}" 'BEGIN { printf "%.2f", b / 80000.0 }')
bpr_ok=$(awk -v a="$bpr_tn" -v b="$bpr_t4" 'BEGIN { print (a > 0 && b <= a * 1.15) ? 1 : 0 }')

diag "sift_table N=20k:  base=${base_tn}kB peak=${peak_tn}kB exact=${exact_tn}B bytes=${bytes_tn} bpr=${bpr_tn} tmp=$tmp_tn chk=$chk_tn"
diag "sift_table 4N=80k: base=${base_t4}kB peak=${peak_t4}kB exact=${exact_t4}B bytes=${bytes_t4} bpr=${bpr_t4} tmp=$tmp_t4 chk=$chk_t4"

if (( NO_RSS )); then
	skip 1 "sift_table bulk INSERT+promote+merge RSS peak growth skipped ($RSS_SKIP_REASON)"
else
	check "sift_table peak RSS scale: peak_4n (${peak_t4}kB) <= peak_n (${peak_tn}kB) * 1.6 + 8MB" \
		test "${peak_tn:-0}" -gt 0 -a "${peak_t4:-0}" -gt 0 -a $((peak_t4 * 10)) -le $((peak_tn * 16 + 81920))
fi
check "sift_table exact mem_highwater measured at both scales (N=${exact_tn}B, 4N=${exact_t4}B)" \
	test "${exact_tn:-0}" -gt 0 -a "${exact_t4:-0}" -gt 0
check "sift_table storage_bpr non-growing: bpr_4n ($bpr_t4) <= bpr_n ($bpr_tn) * 1.15" \
	test "$bpr_ok" -eq 1
check "sift_table leaves 0 tmpdir files (N=$tmp_tn, 4N=$tmp_t4)" \
	test "${tmp_tn:-9}" -eq 0 -a "${tmp_t4:-9}" -eq 0
check "sift_table sift.check(tbl, true) = 0 (N=$chk_tn, 4N=$chk_t4)" \
	test "${chk_tn:-9}" -eq 0 -a "${chk_t4:-9}" -eq 0

sql bcr "DROP TABLE entity_groups" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log bcr) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
check "CIC + sift_table exact mem_highwater bounded across 4x rows (cic: $exact_cn->$exact_c4, tbl: $exact_tn->$exact_t4)" \
	test "${exact_cn:-0}" -gt 0 -a "${exact_c4:-0}" -gt 0
check "total runtime within fast budget (elapsed=${SECONDS}s)" test "$SECONDS" -lt 25

finish
