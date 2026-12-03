#!/usr/bin/env bash
# Fast regression gate for streamed F2 SEC_SKIP_INDEX serialization when a
# SkipStreamCol stops receiving entries before w->gcap grows past 64 granules
# (INT_BITSET64 -> EXACT_SET -> NULL transitions and BLOOM_SB stopping early),
# plus sift.check() full SEC_SKIP_INDEX validation and exact SeqScan parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init sk 1 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
shared_buffers = 64MB"
node_start sk || bail "start failed"
LOG=$(dir sk)/postgres.log

sql sk "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 40,000 scrambled rows -> >= 2 ranged streaming partitions (~20,000 rows each >= SIFT_AUX_SKIP_MIN_ROWS).
# At f2_granule_rows=128, each partition spans ~156 granules (> 64 -> 128 -> 256 gcap growth).
# Within each 20,000-row key range:
#   pos < 6000       (granules 0..46):   v_int is narrow-span (INT_BITSET64), hi_txt is high-card (BLOOM_SB)
#   pos 6000..12999  (granules 47..101): v_int switches to wide-span <=16 distinct (EXACT_SET), hi_txt is NULL
#   pos >= 13000     (granules 102..156): v_int and hi_txt are NULL
# High-entropy pad ensures auto aux skip budget comfortably retains SEC_SKIP_INDEX on the auto index.
sql sk <<'SQL' >/dev/null || bail "table load failed"
CREATE TABLE events (
	k int NOT NULL,
	v_int int,
	hi_txt text,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO events
SELECT
	k,
	CASE
		WHEN (k % 20000) < 6000 THEN 100 + (k % 16)
		WHEN (k % 20000) < 13000 THEN (k % 8) * 1000
		ELSE NULL
	END AS v_int,
	CASE
		WHEN (k % 20000) < 6000 THEN 'tok_' || md5(k::text)
		ELSE NULL
	END AS hi_txt,
	md5(k::text) || md5((k + 100000)::text) || md5((k + 200000)::text) || md5((k + 300000)::text) AS pad
FROM (
	SELECT ((g * 7919) % 40000) AS k
	FROM generate_series(0, 39999) g
) s;

VACUUM (ANALYZE) events;
SQL

# Parity check helper: compare sift_col scan (with skip index active) vs SeqScan via EXCEPT ALL
parity_query() {
	local where=$1
	sql sk "
		SET enable_seqscan = off;
		SET sift.enable_col_scan = on;
		CREATE TEMP TABLE _on AS SELECT k, v_int, hi_txt FROM events WHERE $where;
		SET enable_seqscan = on;
		SET sift.enable_col_scan = off;
		CREATE TEMP TABLE _off AS SELECT k, v_int, hi_txt FROM events WHERE $where;
		SELECT (SELECT count(*) FROM _on) || '|' || (SELECT count(*) FROM (
			(SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
			UNION ALL
			(SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
		) d);" | tail -n 1
}

# Build 1: auto SEC_SKIP_INDEX on streamed F2 build (> 64 granules per partition)
auto_stats=$(sql sk \
	"SET sift.test_limits = 'f2_granule_rows=128'" \
	"SET maintenance_work_mem = '4MB'" \
	"CREATE INDEX events_auto_idx ON events USING sift_col (k, v_int, hi_txt, pad) WITH (key_order = 'k')" \
	"SELECT partitions || '|' || parts_written FROM sift._test_build_stats()" | tail -n 1)
IFS='|' read -r auto_parts auto_written <<<"$auto_stats"
check "auto streamed build used >= 2 ranged partitions ($auto_stats)" \
	test "${auto_parts:-0}" -ge 2 -a "${auto_written:-0}" -ge 2

auto_keys=$(sql sk "SELECT sift._test_f2_check_keys('events_auto_idx')")
auto_grans=$(sed -n 's/.*granules=\([0-9]*\).*/\1/p' <<<"$auto_keys")
auto_has_skip=$(sql sk "SELECT EXISTS (SELECT 1 FROM sift.index_choices('events_auto_idx') WHERE choice = 'skip_index')")
check "auto streamed index has > 128 granules and SEC_SKIP_INDEX ($auto_keys, skip=$auto_has_skip)" \
	test "${auto_grans:-0}" -gt 128 -a "$auto_has_skip" = "t"

auto_chk=$(sql sk "SELECT count(*) FROM sift.check('events_auto_idx'::regclass, true)")
check "auto streamed index passes sift.check(true) ($auto_chk problems)" test "$auto_chk" -eq 0

q_auto_early=$(parity_query "v_int = 105")
check "auto index early INT_BITSET64 equality matches SeqScan ($q_auto_early)" \
	test "${q_auto_early#*|}" = "0" -a "${q_auto_early%|*}" -gt 0

q_auto_late=$(parity_query "v_int = 3000")
check "auto index late EXACT_SET equality matches SeqScan ($q_auto_late)" \
	test "${q_auto_late#*|}" = "0" -a "${q_auto_late%|*}" -gt 0

q_auto_miss=$(parity_query "v_int = 999999")
check "auto index absent integer equality prunes cleanly ($q_auto_miss)" test "$q_auto_miss" = "0|0"

sql sk "DROP INDEX events_auto_idx" >/dev/null || bail "drop auto idx failed"

# Build 2: explicit BLOOM_SB skip_index on hi_txt + int transitions on streamed F2 build
exp_stats=$(sql sk \
	"SET sift.test_limits = 'f2_granule_rows=128'" \
	"SET maintenance_work_mem = '4MB'" \
	"CREATE INDEX events_exp_idx ON events USING sift_col (k, v_int, hi_txt, pad) WITH (key_order = 'k', skip_index = 'hi_txt: bloom')" \
	"SELECT partitions || '|' || parts_written FROM sift._test_build_stats()" | tail -n 1)
IFS='|' read -r exp_parts exp_written <<<"$exp_stats"
check "explicit-bloom streamed build used >= 2 ranged partitions ($exp_stats)" \
	test "${exp_parts:-0}" -ge 2 -a "${exp_written:-0}" -ge 2

exp_keys=$(sql sk "SELECT sift._test_f2_check_keys('events_exp_idx')")
exp_grans=$(sed -n 's/.*granules=\([0-9]*\).*/\1/p' <<<"$exp_keys")
exp_has_skip=$(sql sk "SELECT EXISTS (SELECT 1 FROM sift.index_choices('events_exp_idx') WHERE choice = 'skip_index')")
check "explicit-bloom streamed index has > 128 granules and SEC_SKIP_INDEX ($exp_keys, skip=$exp_has_skip)" \
	test "${exp_grans:-0}" -gt 128 -a "$exp_has_skip" = "t"

exp_chk=$(sql sk "SELECT count(*) FROM sift.check('events_exp_idx'::regclass, true)")
check "explicit-bloom streamed index passes sift.check(true) ($exp_chk problems)" test "$exp_chk" -eq 0

q_exp_early=$(parity_query "v_int = 105")
check "explicit index early INT_BITSET64 equality matches SeqScan ($q_exp_early)" \
	test "${q_exp_early#*|}" = "0" -a "${q_exp_early%|*}" -gt 0

q_exp_late=$(parity_query "v_int = 3000")
check "explicit index late EXACT_SET equality matches SeqScan ($q_exp_late)" \
	test "${q_exp_late#*|}" = "0" -a "${q_exp_late%|*}" -gt 0

q_exp_miss=$(parity_query "v_int = 999999")
check "explicit index absent integer equality prunes cleanly ($q_exp_miss)" test "$q_exp_miss" = "0|0"

q_bloom_hit=$(parity_query "hi_txt = 'tok_' || md5('42') OR hi_txt = 'tok_' || md5('20042')")
check "explicit BLOOM_SB hit across both partitions matches SeqScan ($q_bloom_hit)" test "$q_bloom_hit" = "2|0"

q_bloom_miss=$(parity_query "hi_txt = 'tok_never_present_key'")
check "explicit BLOOM_SB miss prunes cleanly with 0 diffs ($q_bloom_miss)" test "$q_bloom_miss" = "0|0"

quar_cnt=$(sql sk "SELECT count(*) FROM sift.quarantine")
log_errs=$(grep -ac -E 'XX002|INVARIANT|terminated by signal|is damaged|is corrupted' "$LOG" || true)
check "0 quarantined indexes ($quar_cnt) and 0 XX002/corruption/invariant errors in server log ($log_errs)" \
	test "$quar_cnt" -eq 0 -a "$log_errs" -eq 0

finish
