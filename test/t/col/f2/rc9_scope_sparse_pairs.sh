#!/usr/bin/env bash
# Sparse scope pair maintenance & health: hold 1 edited member constant while scaling
# unrelated pairs 16x, plus pure compaction (0 fact decodes), compaction + 1 pair edit
# (postings-only visits), Format 1 pair-journal health check, retained-snapshot parity,
# and sift.check = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 15

n=rc9_sparse_pairs
node_init "$n" 6 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start "$n" || bail "start failed"

sql "$n" \
	"CREATE EXTENSION pg_sift" \
	"CREATE EXTENSION pg_sift_test" \
	"SET sift.test_create_format1 = off" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"CREATE TABLE dim_pairs (member int NOT NULL, grp int NOT NULL, PRIMARY KEY (member, grp)) WITH (autovacuum_enabled = false)" \
	"CREATE TABLE facts (id int PRIMARY KEY, member int NOT NULL, event_date date NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO dim_pairs SELECT m, 1 + (m - 1) % 32 FROM generate_series(1, 2000) m" \
	"INSERT INTO facts SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), i % 4, (i % 97) + 1 FROM generate_series(1, 4096) i" \
	"VACUUM (FREEZE, ANALYZE) facts, dim_pairs" \
	"CREATE INDEX facts_base ON facts USING sift_col (id, member, event_date, kind, amount) WITH (key_order = 'member, event_date', preagg = 'off', track_changes = 'ctid')" \
	"CREATE INDEX facts_scope ON facts USING sift_scope (member, event_date) WITH (base = 'facts_base', pairs = 'dim_pairs(member, grp)', dims = 'kind', measures = 'amount', refresh = 'manual')" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" >/dev/null || bail "setup failed"

sql "$n" "CREATE FUNCTION pg_temp_parity(q text) RETURNS bool LANGUAGE plpgsql AS \$\$
DECLARE
	diff_cnt bigint;
	sift_rows text[];
	pg_rows text[];
BEGIN
	EXECUTE format('SELECT array_agg(r::text ORDER BY r::text) FROM (%s) r', q) INTO sift_rows;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT array_agg(r::text ORDER BY r::text) FROM (%s) r', q) INTO pg_rows;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT unnest(coalesce(sift_rows, ARRAY[]::text[])) EXCEPT ALL SELECT unnest(coalesce(pg_rows, ARRAY[]::text[])))
		UNION ALL
		(SELECT unnest(coalesce(pg_rows, ARRAY[]::text[])) EXCEPT ALL SELECT unnest(coalesce(sift_rows, ARRAY[]::text[])))
	) d;
	RETURN diff_cnt = 0;
END \$\$" >/dev/null || bail "helper failed"

q_g1="SELECT kind, count(*), sum(amount), min(amount), max(amount) FROM facts JOIN dim_pairs USING (member) WHERE grp = 1 GROUP BY kind ORDER BY kind"
q_g2="SELECT kind, count(*), sum(amount), min(amount), max(amount) FROM facts JOIN dim_pairs USING (member) WHERE grp = 2 GROUP BY kind ORDER BY kind"

# 1. Health must NOT recommend format_upgrade_available on the active Format 1 pair journal.
journal_offered=$(sql "$n" "SELECT count(*) FROM sift.health() WHERE check_name = 'format_upgrade_available'")
check "sift.health() does not offer format_upgrade_available on active Format 1 pair journal" test "$journal_offered" -eq 0

# 2. Baseline 1x unrelated pairs (2,000): edit 1 member, inspect health + maintain, check retained snapshot.
snap_out=$(dir "$n")/snap1.out
sess_open "$n" s1
sess_say s1 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 's1_pre:' || pg_temp_parity(\$q\$$q_g1\$q\$) || '|' || pg_temp_parity(\$q\$$q_g2\$q\$);"
wait_for "grep -q '^s1_pre:' '$snap_out' 2>/dev/null || grep -q '^s1_pre:' '$(dir "$n")/s1.out' 2>/dev/null" 30 || bail "s1 pre failed"

out1=$(sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"UPDATE dim_pairs SET grp = 2 WHERE member = 1" \
	"SELECT sift._test_f2_scope_build_stats(true)" \
	"SELECT sift._test_f2_scope_refresh_stats(true)" \
	"SELECT count(*) FROM sift.health('facts_scope') WHERE check_name = 'derived_lag'" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" \
	"SELECT format('stat1|%s|%s|%s|%s|%s|%s', s.full, s.granules, s.row_decodes, s.physical_granule_visits, (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.refresh.incremental' AND resource_id = 'f2s_merge_pairs.visits'), (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.pair.ckpt_v2' AND resource_id = 'pck2_pairmap.visits')) FROM sift._test_f2_scope_build_stats(false) s" \
	"SELECT format('chk1|%s|%s|%s', (SELECT count(*) FROM sift.check('facts_scope')), pg_temp_parity(\$q\$$q_g1\$q\$), pg_temp_parity(\$q\$$q_g2\$q\$))")

stat1=$(grep '^stat1|' <<<"$out1")
chk1=$(grep '^chk1|' <<<"$out1")
g1_1x=$(cut -d'|' -f3 <<<"$stat1")
check "1x sparse pair edit: 0 full builds, 0 merge_pairs, 0 pck2_pairmap" \
	test "$(cut -d'|' -f2 <<<"$stat1")|$(cut -d'|' -f6 <<<"$stat1")|$(cut -d'|' -f7 <<<"$stat1")" == "0|0|0"
check "1x sparse pair edit: visits only edited member granules (<= 4 of 64)" test "$g1_1x" -gt 0 -a "$g1_1x" -le 4
check "1x sparse pair edit: sift.check=0 and exact EXCEPT ALL parity" test "$chk1" == "chk1|0|t|t"

sess_say s1 "SELECT 's1_post:' || pg_temp_parity(\$q\$$q_g1\$q\$) || '|' || pg_temp_parity(\$q\$$q_g2\$q\$); COMMIT;"
wait_for "grep -q 's1_post:' '$(dir "$n")/s1.out' 2>/dev/null" 30 || bail "s1 post failed"
check "1x retained snapshot preserves exact bidirectional EXCEPT ALL parity" grep -q '^s1_post:true|true$' "$(dir "$n")/s1.out"
sess_close s1

# 3. Reset member 1 to grp=1 and scale unrelated pairs by 16x (to 32,000 pairs) while holding 1 edited member constant.
sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"UPDATE dim_pairs SET grp = 1 WHERE member = 1" \
	"INSERT INTO dim_pairs SELECT m, 3 + (m % 30) FROM generate_series(2001, 32000) m" \
	"VACUUM (FREEZE, ANALYZE) dim_pairs" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" >/dev/null || bail "16x pair load failed"

out16=$(sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"UPDATE dim_pairs SET grp = 2 WHERE member = 1" \
	"SELECT sift._test_f2_scope_build_stats(true)" \
	"SELECT sift._test_f2_scope_refresh_stats(true)" \
	"SELECT count(*) FROM sift.health('facts_scope') WHERE check_name = 'derived_lag'" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" \
	"SELECT format('stat16|%s|%s|%s|%s|%s|%s', s.full, s.granules, s.row_decodes, s.physical_granule_visits, (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.refresh.incremental' AND resource_id = 'f2s_merge_pairs.visits'), (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.pair.ckpt_v2' AND resource_id = 'pck2_pairmap.visits')) FROM sift._test_f2_scope_build_stats(false) s" \
	"SELECT format('chk16|%s|%s|%s', (SELECT count(*) FROM sift.check('facts_scope')), pg_temp_parity(\$q\$$q_g1\$q\$), pg_temp_parity(\$q\$$q_g2\$q\$))")

stat16=$(grep '^stat16|' <<<"$out16")
chk16=$(grep '^chk16|' <<<"$out16")
g1_16x=$(cut -d'|' -f3 <<<"$stat16")
check "16x sparse pair edit: 0 full builds, 0 merge_pairs, 0 pck2_pairmap" \
	test "$(cut -d'|' -f2 <<<"$stat16")|$(cut -d'|' -f6 <<<"$stat16")|$(cut -d'|' -f7 <<<"$stat16")" == "0|0|0"
check "16x sparse pair edit: granule visits constant vs 1x ($stat1 vs $stat16)" test "$g1_16x" -le 4 -a "$g1_16x" -eq "$g1_1x"
check "16x sparse pair edit: sift.check=0 and exact EXCEPT ALL parity" test "$chk16" == "chk16|0|t|t"

# 4. Pure compaction: add 2 clean L1 parts, compact purely, maintain -> 0 fact decodes.
sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"INSERT INTO facts SELECT i, 103 + ((i - 1) % 16), DATE '2025-02-01' + (i % 10), i % 4, (i % 73) + 1 FROM generate_series(10001, 10256) i" \
	"SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab" \
	"WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0) SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL" \
	"INSERT INTO facts SELECT i, 135 + ((i - 1) % 16), DATE '2025-02-11' + (i % 10), i % 4, (i % 73) + 1 FROM generate_series(10257, 10512) i" \
	"SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab" \
	"WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0) SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" >/dev/null || bail "pure compact setup failed"

out_pure=$(sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"WITH ordered AS (SELECT part_gen, row_number() OVER (ORDER BY part_gen DESC) AS rn FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0), two AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM ordered WHERE rn <= 2) SELECT done FROM two, sift._test_f2_compact('facts_base', 1, NULL, two.ids)" \
	"SELECT sift._test_f2_scope_build_stats(true)" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" \
	"SELECT format('pure|%s|%s|%s|%s', s.full, s.granules, s.row_decodes, s.last_mode) FROM sift._test_f2_scope_build_stats(false) s" \
	"SELECT format('pure_chk|%s|%s|%s', (SELECT count(*) FROM sift.check('facts_scope')), pg_temp_parity(\$q\$$q_g1\$q\$), pg_temp_parity(\$q\$$q_g2\$q\$))")

check "pure compaction decodes 0 facts via handoff" grep -q '^pure|0|0|0|handoff$' <<<"$out_pure"
check "pure compaction: sift.check=0 and exact EXCEPT ALL parity" grep -q '^pure_chk|0|t|t$' <<<"$out_pure"

# 5. Compaction + 1 pair edit: visits only the edited member's postings, 0 full builds, 0 merge_pairs.
sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"INSERT INTO facts SELECT i, 131 + ((i - 1) % 16), DATE '2025-03-01' + (i % 10), i % 4, (i % 73) + 1 FROM generate_series(11001, 11256) i" \
	"SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab" \
	"WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0) SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL" \
	"INSERT INTO facts SELECT i, 163 + ((i - 1) % 16), DATE '2025-03-11' + (i % 10), i % 4, (i % 73) + 1 FROM generate_series(11257, 11512) i" \
	"SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo)) FROM sift._test_f2_partitions('facts_base') WHERE has_slab" \
	"WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0) SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" >/dev/null || bail "combined setup failed"

sess_open "$n" s2
sess_say s2 "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 's2_pre:' || pg_temp_parity(\$q\$$q_g1\$q\$) || '|' || pg_temp_parity(\$q\$$q_g2\$q\$);"
wait_for "grep -q '^s2_pre:' '$(dir "$n")/s2.out' 2>/dev/null" 30 || bail "s2 pre failed"

out_comb=$(sql "$n" \
	"SET sift.test_limits = 'f2_granule_rows=64'" \
	"WITH ordered AS (SELECT part_gen, row_number() OVER (ORDER BY part_gen DESC) AS rn FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0), two AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM ordered WHERE rn <= 2) SELECT done FROM two, sift._test_f2_compact('facts_base', 1, NULL, two.ids)" \
	"UPDATE dim_pairs SET grp = 1 WHERE member = 1" \
	"SELECT sift._test_f2_scope_build_stats(true)" \
	"SELECT count(*) FROM sift.health('facts_scope') WHERE check_name = 'derived_lag'" \
	"SELECT NOT busy FROM sift.maintain('facts_scope')" \
	"SELECT format('comb|%s|%s|%s|%s|%s', s.full, s.granules, s.physical_granule_visits, (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.refresh.incremental' AND resource_id = 'f2s_merge_pairs.visits'), (SELECT coalesce(max(backend_visits), 0) FROM sift._test_phases() WHERE phase_id = 'scope.pair.ckpt_v2' AND resource_id = 'pck2_pairmap.visits')) FROM sift._test_f2_scope_build_stats(false) s" \
	"SELECT format('comb_chk|%s|%s|%s', (SELECT count(*) FROM sift.check('facts_scope')), pg_temp_parity(\$q\$$q_g1\$q\$), pg_temp_parity(\$q\$$q_g2\$q\$))")

comb=$(grep '^comb|' <<<"$out_comb")
comb_chk=$(grep '^comb_chk|' <<<"$out_comb")
check "compaction + 1 pair edit: 0 full builds, 0 merge_pairs, 0 pck2_pairmap" \
	test "$(cut -d'|' -f2 <<<"$comb")|$(cut -d'|' -f5 <<<"$comb")|$(cut -d'|' -f6 <<<"$comb")" == "0|0|0"
check "compaction + 1 pair edit: visits only edited member postings ($comb)" test "$(cut -d'|' -f3 <<<"$comb")" -gt 0 -a "$(cut -d'|' -f3 <<<"$comb")" -le 4
check "compaction + 1 pair edit: sift.check=0 and exact EXCEPT ALL parity" test "$comb_chk" == "comb_chk|0|t|t"

sess_say s2 "SELECT 's2_post:' || pg_temp_parity(\$q\$$q_g1\$q\$) || '|' || pg_temp_parity(\$q\$$q_g2\$q\$); COMMIT;"
wait_for "grep -q 's2_post:' '$(dir "$n")/s2.out' 2>/dev/null" 30 || bail "s2 post failed"
check "compaction + 1 pair edit: retained snapshot preserves exact EXCEPT ALL parity" grep -q '^s2_post:true|true$' "$(dir "$n")/s2.out"
sess_close s2

# 6. Final check that sift.health() still reports 0 format_upgrade_available on the Format 1 pair journal.
journal_final=$(sql "$n" "SELECT count(*) FROM sift.health() WHERE check_name = 'format_upgrade_available'")
check "sift.health() still reports 0 format_upgrade_available after compaction and edits" test "$journal_final" -eq 0
