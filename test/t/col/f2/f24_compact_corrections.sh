#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 10
node_init f24c 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start f24c || bail "start failed"

sql f24c <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.format_version = '2.4';
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION public.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
	DROP TABLE _sift_accel, _sift_native;
	RETURN diff_cnt = 0;
END $$;

CREATE TABLE records (id int PRIMARY KEY, grp int, amount int, note text) USING sift_table;
INSERT INTO records
	SELECT i, i % 4, 50 + ((i / 4) % 4) * 10, 'init'
	FROM generate_series(1, 512) i;
INSERT INTO records
	SELECT 512 + i, i % 4, 50 + ((i / 4) % 4) * 10, 'init'
	FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) records;

CREATE INDEX records_pa_part ON records USING sift_preagg (grp) INCLUDE (amount)
	WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX records_pa_gran ON records USING sift_preagg (grp) INCLUDE (amount)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX records_pa_glob ON records USING sift_preagg (grp) INCLUDE (amount)
	WITH (granularity = 'global', refresh = 'manual');
SQL

caps=$(sql f24c "SELECT format_minor = 4 AND (compat_flags & (1::bigint << 44)) <> 0
	FROM sift._test_f2_meta_caps('records')")
check "Format 2.4 capability bit 44 is set on base table" test "$caps" = "t"

# 1. Unrefreshed folded deletes (delete 16 middle-value rows in granule 0 -> > 1% so VACUUM compacts and folds deletes)
sql f24c <<'SQL' >/dev/null || bail "folded delete setup failed"
DELETE FROM records WHERE id IN (4, 5, 6, 7, 8, 9, 10, 11, 20, 21, 22, 23, 24, 25, 26, 27);
SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) records;
RESET sift.dead_rewrite_pct;
SQL

del_rescan=$(sql f24c <<'SQL' | tail -n 1
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('records_pa_part');
SELECT busy FROM sift.maintain('records_pa_gran');
SELECT busy FROM sift.maintain('records_pa_glob');
SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
)
check "Folded delete corrections applied with 0 base rescans" test "$del_rescan" = "0"

del_parity=$(sql f24c "SET sift.agg_force = on;
	SELECT public.exact_parity('SELECT grp, count(*), sum(amount) FROM records GROUP BY grp')")
check "Exact bidirectional EXCEPT ALL parity after folded deletes" test "$del_parity" = "t"

# 2. Unrefreshed folded column-delta updates (update amount, compact immediately)
sql f24c <<'SQL' >/dev/null || bail "folded update setup failed"
UPDATE records SET amount = amount + 15 WHERE id IN (6, 10, 14, 18, 22, 26);
VACUUM (FREEZE) records;
SQL

upd_rescan=$(sql f24c <<'SQL' | tail -n 1
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('records_pa_part');
SELECT busy FROM sift.maintain('records_pa_gran');
SELECT busy FROM sift.maintain('records_pa_glob');
SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
)
check "Folded update corrections applied with 0 base rescans" test "$upd_rescan" = "0"

upd_parity=$(sql f24c "SET sift.agg_force = on;
	SELECT public.exact_parity('SELECT grp, count(*), sum(amount) FROM records GROUP BY grp')")
check "Exact bidirectional EXCEPT ALL parity after folded updates" test "$upd_parity" = "t"

# 3. Zero double-apply: maintain records_pa_part BEFORE compaction, leave records_pa_gran unrefreshed,
#    then compact both deletes and updates together (within single granule so exact runs hold for granule mode too).
sql f24c <<'SQL' >/dev/null || bail "mixed pre-maintain setup failed"
DELETE FROM records WHERE id IN (133, 137, 141, 145, 149, 153, 157, 161, 165, 169, 173, 177);
UPDATE records SET amount = amount + 9 WHERE id IN (134, 138, 142, 146);
SET sift.dead_rewrite_pct = 90;
VACUUM (FREEZE) records;
RESET sift.dead_rewrite_pct;
SELECT busy FROM sift.maintain('records_pa_part');
SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) records;
RESET sift.dead_rewrite_pct;
SQL

mix_rescan=$(sql f24c <<'SQL' | tail -n 1
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('records_pa_part');
SELECT busy FROM sift.maintain('records_pa_gran');
SELECT busy FROM sift.maintain('records_pa_glob');
SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
)
check "Mixed pre-maintained + unrefreshed folded corrections apply with 0 base rescans" test "$mix_rescan" = "0"

mix_parity=$(sql f24c "SET sift.agg_force = on;
	SELECT public.exact_parity('SELECT grp, count(*), sum(amount) FROM records GROUP BY grp')")
check "Zero double-apply: exact bidirectional EXCEPT ALL parity holds" test "$mix_parity" = "t"

# 4. Crash/restart durability of acknowledgement watermarks (corr_ack_seq)
node_stop f24c
node_start f24c || bail "restart failed"

re_rescan=$(sql f24c <<'SQL' | tail -n 1
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('records_pa_part');
SELECT busy FROM sift.maintain('records_pa_gran');
SELECT busy FROM sift.maintain('records_pa_glob');
SELECT value FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SQL
)
check "Post-restart re-maintain is idempotent (0 base rescans, watermark durable)" test "$re_rescan" = "0"

post_parity=$(sql f24c "SET sift.agg_force = on;
	SELECT public.exact_parity('SELECT grp, count(*), sum(amount) FROM records GROUP BY grp')")
check "Post-restart exact bidirectional EXCEPT ALL parity holds" test "$post_parity" = "t"

clean=$(sql f24c "SELECT
	(SELECT count(*) = 0 FROM sift.check('records')) AND
	(SELECT count(*) = 0 FROM sift.check('records_pa_part')) AND
	(SELECT count(*) = 0 FROM sift.check('records_pa_gran')) AND
	(SELECT count(*) = 0 FROM sift.check('records_pa_glob'))")
check "sift.check reports 0 issues across base table and all preagg indexes" test "$clean" = "t"

finish
