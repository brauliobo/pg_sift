#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Scope incremental refresh scaling: 1 dirty partition + 1 changed member while scaling
# partitions, runs/partition, and key-range chunks must keep descriptor, run, and chunk
# visits bounded (no O(R^2) generation-run scan, no whole-index partition/chunk walks,
# and V3 lineage handoff restricted to affected partitions).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 12

node_init p2scale 0 "autovacuum = off
sift.async_maintenance = off
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start p2scale || bail "start failed"

sql p2scale "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# Helper: build a table with NPARTS partitions (members 1..NPARTS*40), RPP runs in partition 1,
# then dirty partition 1 (1 new flushed part) + edit 1 member, and measure debug1 counters.
run_part_scale() {
	local tag=$1 nparts=$2 rpp=$3 nkeys=$4
	local splits=$((nparts - 1))
	local nmem=$((nparts * 40))
	local extra_sql=""
	local r
	for ((r = 2; r <= rpp; r++)); do
		local m_lo=$((21 + (r - 2)))
		extra_sql+="
INSERT INTO facts_${tag}
SELECT $((nmem * 10 + r * 100)) + i, ${m_lo}, date '2025-02-01' + (${r} % 25), (i % 30) + 1
FROM generate_series(1, 64) i;
SELECT sift._test_f2_slab_flush('facts_${tag}_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_${tag}_base') WHERE part_id = 1 AND has_slab;
"
	done
	sql p2scale 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE pairs_${tag} (m int NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO pairs_${tag} SELECT m, 1 + ((m - 1) % ${nkeys}) FROM generate_series(1, ${nmem}) m;
VACUUM (FREEZE, ANALYZE) pairs_${tag};

CREATE TABLE facts_${tag} (id int NOT NULL, m int NOT NULL, day date NOT NULL, val int NOT NULL)
	WITH (autovacuum_enabled = false);
CREATE INDEX facts_${tag}_base ON facts_${tag} USING sift_col (id, m, day, val)
	WITH (key_order = 'm, day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('facts_${tag}_base', 1, NULL, ${splits}, 40);

-- Populate all partitions with 1 compacted part each (>= SIFT_SCOPE_PART_ALIGN_GRANS granules/partition for Native V3).
-- Keep partition 1 initial rows in m in 1..20 so extra runs (m >= 21) have disjoint keys for pure compaction handoff.
INSERT INTO facts_${tag}
SELECT i,
	CASE WHEN 1 + ((i - 1) % ${nmem}) <= 40 THEN 1 + ((i - 1) % 20) ELSE 1 + ((i - 1) % ${nmem}) END,
	date '2025-01-01' + ((i - 1) % 30), (i % 50) + 1
FROM generate_series(1, ${nmem} * 10) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_${tag}_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_${tag}_base') WHERE has_slab;
SELECT bool_and(c.done)
FROM sift._test_f2_partitions('facts_${tag}_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_${tag}_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_${tag}_base', part.part_id, part.key_lo, g.ids) c;
${extra_sql}
ANALYZE facts_${tag};
CREATE INDEX facts_${tag}_scope ON facts_${tag} USING sift_scope (m, day)
	WITH (base = 'facts_${tag}_base', pairs = 'pairs_${tag}(m, k)', measures = 'val', refresh = 'manual');

-- Dirty ONLY partition 1 (1 new flushed part with disjoint m=39) + edit 1 member in pairs.
INSERT INTO facts_${tag}
SELECT 900000 + i, 39, date '2025-03-01', 7
FROM generate_series(1, 64) i;
SELECT sift._test_f2_slab_flush('facts_${tag}_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_${tag}_base') WHERE part_id = 1 AND has_slab;
UPDATE pairs_${tag} SET k = CASE WHEN k = 1 THEN 2 ELSE 1 END WHERE m = 1;

SET client_min_messages = debug1;
SELECT 'maint_begin_${tag}';
SELECT sift.maintain('facts_${tag}_scope');
SELECT 'maint_end_${tag}';
RESET client_min_messages;

SET sift.agg_force = on;
CREATE TEMP TABLE s_${tag} AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM facts_${tag} f JOIN pairs_${tag} p USING (m) GROUP BY p.k;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE h_${tag} AS
	SELECT p.k, count(*) AS cnt, sum(f.val) AS total
	FROM facts_${tag} f JOIN pairs_${tag} p USING (m) GROUP BY p.k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'parity_${tag}',
	NOT EXISTS (TABLE s_${tag} EXCEPT ALL TABLE h_${tag}) AND
	NOT EXISTS (TABLE h_${tag} EXCEPT ALL TABLE s_${tag}),
	NOT EXISTS (SELECT FROM sift.check('facts_${tag}_scope'));
SQL
}

extract_field() {
	local text=$1 pat=$2 key=$3
	awk -v pat="$pat" -v key="$key" '
		$0 ~ pat {
			for (i = 1; i <= NF; i++) {
				if (index($i, key "=") == 1) val = substr($i, length(key) + 2) + 0
			}
		}
		END { print val + 0 }
	' <<<"$text"
}

# 1. Scale partitions 4 -> 24 (6x) with 1 dirty partition + 1 changed member.
out_p4=$(run_part_scale p4 4 2 16) || bail "p4 failed: $out_p4"
out_p24=$(run_part_scale p24 24 2 16) || bail "p24 failed: $out_p24"

m_p4=$(awk '/maint_begin_p4/{p=1} /maint_end_p4/{p=0} p' <<<"$out_p4")
m_p24=$(awk '/maint_begin_p24/{p=1} /maint_end_p24/{p=0} p' <<<"$out_p24")

diff_skip_24=$(extract_field "$m_p24" "scope diff parts:" "skipped")
diff_desc_4=$(extract_field "$m_p4" "scope diff parts:" "descriptors")
diff_desc_24=$(extract_field "$m_p24" "scope diff parts:" "descriptors")
ref_lazy_24=$(extract_field "$m_p24" "scope refresh parts:" "lazy")
ref_desc_4=$(extract_field "$m_p4" "scope refresh parts:" "descriptors")
ref_desc_24=$(extract_field "$m_p24" "scope refresh parts:" "descriptors")

check "24 partitions: diff skips untouched partitions (skipped=$diff_skip_24)" test "$diff_skip_24" -ge 20
check "6x partitions: diff descriptor visits stay bounded (4p=$diff_desc_4, 24p=$diff_desc_24)" test "$diff_desc_24" -le $((diff_desc_4 + 4))
check "24 partitions: refresh_parts keeps untouched partitions lazy (lazy=$ref_lazy_24)" test "$ref_lazy_24" -ge 20
check "6x partitions: refresh_parts descriptor visits stay bounded (4p=$ref_desc_4, 24p=$ref_desc_24)" test "$ref_desc_24" -le $((ref_desc_4 + 4))
check "partition scaling: heap parity and sift.check pass" bash -c 'grep -qx "parity_p4|t|t" <<<"$1" && grep -qx "parity_p24|t|t" <<<"$2"' _ "$out_p4" "$out_p24"

# 2. Scale runs/partition (2 -> 12 runs in partition 1): verify linear O(R) v3_run_visits (not O(R^2)).
out_r12=$(run_part_scale r12 8 12 16) || bail "r12 failed: $out_r12"
m_r12=$(awk '/maint_begin_r12/{p=1} /maint_end_r12/{p=0} p' <<<"$out_r12")
rv_r12=$(extract_field "$m_r12" "scope refresh parts:" "v3_run_visits")

check "12 runs/partition: v3_run_visits stays linear, not quadratic (visits=$rv_r12, R^2=144)" test "$rv_r12" -ge 12 -a "$rv_r12" -le 30
check "12 runs/partition: heap parity and sift.check pass" grep -qx 'parity_r12|t|t' <<<"$out_r12"

# 3. V3 lineage handoff on 1 compacted partition out of 24 partitions: only 1 affected partition read.
out_ho=$(sql p2scale 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
-- First compact the two L0 parts of partition 1 so all parts in partition 1 are frozen L1 with disjoint keys,
-- sync the scope summary, then run a pure granule-preserving compaction of partition 1.
SELECT c.done
FROM sift._test_f2_partitions('facts_p24_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_p24_base', part.part_id, part.key_lo) p
	WHERE p.level = 0
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_p24_base', part.part_id, part.key_lo, g.ids) c
WHERE part.part_id = 1;
SELECT sift.maintain('facts_p24_scope');

SELECT c.done
FROM sift._test_f2_partitions('facts_p24_base') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('facts_p24_base', part.part_id, part.key_lo) p
) g
CROSS JOIN LATERAL sift._test_f2_compact('facts_p24_base', part.part_id, part.key_lo, g.ids) c
WHERE part.part_id = 1;

SET client_min_messages = debug1;
SELECT 'ho_begin';
SELECT sift.maintain('facts_p24_scope');
SELECT 'ho_end';
RESET client_min_messages;

SELECT 'ho_check', NOT EXISTS (SELECT FROM sift.check('facts_p24_scope'));
SQL
) || bail "handoff failed: $out_ho"

m_ho=$(awk '/ho_begin/{p=1} /ho_end/{p=0} p' <<<"$out_ho")
ho_aff=$(extract_field "$m_ho" "scope handoff v3:" "affected")
ho_runs=$(extract_field "$m_ho" "scope handoff v3:" "runs_read")
ho_ok=$(extract_field "$m_ho" "scope handoff v3:" "ok")

check "V3 handoff on 1 of 24 partitions: affected=1 and ok=1 (affected=$ho_aff ok=$ho_ok)" test "$ho_aff" -eq 1 -a "$ho_ok" -eq 1
check "V3 handoff on 1 of 24 partitions: runs_read restricted to affected partition ($ho_runs <= 8)" test "$ho_runs" -gt 0 -a "$ho_runs" -le 8
check "V3 handoff: sift.check passes" grep -qx 'ho_check|t' <<<"$out_ho"

# 4. Chunk scaling: many scope keys producing multiple key-range chunks -> indexed O(log C) chunk visits.
out_ch=$(sql p2scale 2>&1 <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE cpairs (m int NOT NULL, k int NOT NULL, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false);
INSERT INTO cpairs SELECT m, m FROM generate_series(1, 2000) m;
VACUUM (FREEZE, ANALYZE) cpairs;

CREATE TABLE cfacts (id int NOT NULL, m int NOT NULL, day date NOT NULL, val int NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO cfacts
SELECT i, 1 + ((i - 1) % 2000), date '2025-01-01' + ((i - 1) % 180), (i % 100) + 1
FROM generate_series(1, 8000) i;
VACUUM (FREEZE, ANALYZE) cfacts;
CREATE INDEX cfacts_base ON cfacts USING sift_col (id, m, day, val)
	WITH (key_order = 'm, day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX cfacts_scope ON cfacts USING sift_scope (m, day)
	WITH (base = 'cfacts_base', pairs = 'cpairs(m, k)', measures = 'val', refresh = 'manual');

-- Edit 1 member (1-2 dirty keys): dirty chunk resolution uses indexed key-range binary search.
UPDATE cpairs SET k = 2 WHERE m = 1;
SET client_min_messages = debug1;
SELECT 'ch_begin';
SELECT sift.maintain('cfacts_scope');
SELECT 'ch_end';
RESET client_min_messages;

SELECT 'ch_check', NOT EXISTS (SELECT FROM sift.check('cfacts_scope'));
SQL
) || bail "chunk scaling failed: $out_ch"

m_ch=$(awk '/ch_begin/{p=1} /ch_end/{p=0} p' <<<"$out_ch")
ch_total=$(extract_field "$m_ch" "scope dirty chunks:" "total")
ch_dirty=$(extract_field "$m_ch" "scope dirty chunks:" "dirty")
ch_visits=$(extract_field "$m_ch" "scope dirty chunks:" "visits")

check "indexed dirty chunk resolution: visits stay bounded (total=$ch_total dirty=$ch_dirty visits=$ch_visits)" test "$ch_total" -ge 1 -a "$ch_dirty" -ge 1 -a "$ch_visits" -le 32 -a \( "$ch_total" -le 4 -o "$ch_visits" -lt "$ch_total" \)
check "chunk scaling: sift.check passes" grep -qx 'ch_check|t' <<<"$out_ch"

finish
