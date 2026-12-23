#!/usr/bin/env bash
# Pre-RC11 Format 2.4 Wire-Compatibility Gates (Lane M4-D):
#   1. Bit 48 (SIFT_F24_DERIVED_DIAGNOSTICS) gates PGD3 HAS_DIAG & reserved fields under format_write_ceiling.
#   2. Bit 51 (SIFT_F24_FSM_STRUCT_HEAD) gates nonzero FSM structural queue logical head under format_write_ceiling.
#   3. Existing unmarked HEAD roots/pages read cleanly; unsupported capability bit refuses with 0A000 and 0 quarantine.
#   4. Crash recovery, standby replay, partial queue drain & append-after-drain.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 19
p=rc11_p
s=rc11_s

node_init "$p" 1 "wal_level = replica
max_wal_senders = 4
full_page_writes = on
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.test_create_format1 = off"
node_start "$p" || bail "start primary"

set_ceiling() {
	local val=$1
	sql "$p" "ALTER SYSTEM SET sift.format_write_ceiling = '$val'" "SELECT pg_reload_conf()" >/dev/null || bail "set ceiling $val"
	wait_for "[[ \$(sql $p \"SHOW sift.format_write_ceiling\") == $val ]]" 10
}

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pageinspect;

CREATE FUNCTION public.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE FUNCTION public.set_meta_flags(regclass, int8, int8) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_set_meta_flags' LANGUAGE C STRICT;

CREATE FUNCTION public.clear_meta_flags(regclass, int8, int8) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_clear_meta_flags' LANGUAGE C STRICT;

CREATE FUNCTION public.u32le(pg bytea, off int) RETURNS int8 LANGUAGE sql IMMUTABLE STRICT AS $$
	SELECT get_byte(pg, off)::int8
	     + (get_byte(pg, off + 1)::int8 << 8)
	     + (get_byte(pg, off + 2)::int8 << 16)
	     + (get_byte(pg, off + 3)::int8 << 24);
$$;

CREATE FUNCTION public.u64le(pg bytea, off int) RETURNS int8 LANGUAGE sql IMMUTABLE STRICT AS $$
	SELECT public.u32le(pg, off) + (public.u32le(pg, off + 4) << 32);
$$;

CREATE FUNCTION public.pgd3_root_diag(rel regclass, OUT flags int8, OUT slack int8, OUT diag_ver int8, OUT diag_dirty int8)
RETURNS record LANGUAGE sql AS $$
	WITH r AS (
		SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b,
			LATERAL sift._test_page(rel, b) p
		WHERE p.type = 50 ORDER BY p.gen DESC, b DESC LIMIT 1
	), pg AS (
		SELECT get_raw_page(rel::text, r.b::int) AS raw FROM r
	)
	SELECT public.u32le(raw, 24 + 64 + 64),
	       public.u64le(raw, 24 + 64 + 80),
	       public.u32le(raw, 24 + 64 + 88),
	       public.u32le(raw, 24 + 64 + 92)
	FROM pg;
$$;

CREATE FUNCTION public.fsm_struct_head_pad(rel regclass, OUT head_blk int8, OUT nentries int8, OUT pad int8)
RETURNS record LANGUAGE sql AS $$
	WITH root AS (
		SELECT public.u32le(get_raw_page(rel::text, 1), 24 + 8088 + 8) AS blk
	), pg AS (
		SELECT blk, get_raw_page(rel::text, blk::int) AS raw FROM root WHERE blk < 4294967295
	)
	SELECT blk, public.u32le(raw, 24 + 12), public.u32le(raw, 24 + 20) FROM pg;
$$;

CREATE TABLE facts (id int PRIMARY KEY, grp int NOT NULL, v int NOT NULL) WITH (fillfactor = 50);
INSERT INTO facts SELECT i, i % 8, (i % 97) + 1 FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) facts;
SQL

# Base indexes + derived preagg under ceiling 2.3 and 2.4
set_ceiling 2.3
sql "$p" <<'SQL' >/dev/null || bail "setup 2.3"
CREATE INDEX col_23 ON facts USING sift_col (id, grp, v) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)');
CREATE INDEX pa_23 ON facts USING sift_preagg (grp) INCLUDE (v) WITH (base = 'col_23', granularity = 'granule', refresh = 'manual');
SQL

set_ceiling 2.4
sql "$p" <<'SQL' >/dev/null || bail "setup 2.4"
CREATE INDEX col_24 ON facts USING sift_col (id, grp, v) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)');
CREATE INDEX pa_24 ON facts USING sift_preagg (grp) INCLUDE (v) WITH (base = 'col_24', granularity = 'granule', refresh = 'manual');
SQL

# Start hot standby so it replays both 2.3 and 2.4 WAL records.
node_clone "$p" "$s" 2 "shared_preload_libraries = 'pg_sift'"
node_start "$s" || bail "start standby"

# 1. Bit 48 (SIFT_F24_DERIVED_DIAGNOSTICS) under ceiling 2.3: unset, HAS_DIAG=0, reserved fields=0
out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 48)) = 0, c.minor <= 3,
	       (d.flags & 32) = 0, d.slack = 0, d.diag_ver = 0, d.diag_dirty = 0,
	       st.slack_bytes IS NULL, (SELECT count(*) FROM sift.check('pa_23', true)) = 0
	FROM public.meta_caps('pa_23') c, public.pgd3_root_diag('pa_23') d, sift.status('pa_23') st")
check "ceiling 2.3 keeps bit 48 unset, HAS_DIAG=0, reserved diag fields=0" test "$out" = "t|t|t|t|t|t|t|t"

# 2. Bit 48 under ceiling 2.4: set atomically with root, HAS_DIAG=1, diag_ver=1, slack_bytes populated
out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 48)) <> 0, c.minor = 4,
	       (d.flags & 32) <> 0, (d.diag_ver & 65535) = 1, d.slack > 0,
	       st.slack_bytes = d.slack, (SELECT count(*) FROM sift.check('pa_24', true)) = 0
	FROM public.meta_caps('pa_24') c, public.pgd3_root_diag('pa_24') d, sift.status('pa_24') st")
check "ceiling 2.4 sets bit 48 atomically with PGD3 HAS_DIAG" test "$out" = "t|t|t|t|t|t|t"

# 3. Existing unmarked HEAD diagnostic root (clear bit 48 while HAS_DIAG remains on root) still reads cleanly
out=$(sql "$p" "
	SELECT public.clear_meta_flags('pa_24', (1::int8 << 48), 0);
	SELECT (c.compat & (1::int8 << 48)) = 0, (d.flags & 32) <> 0,
	       st.slack_bytes = d.slack, (SELECT count(*) FROM sift.check('pa_24', true)) = 0
	FROM public.meta_caps('pa_24') c, public.pgd3_root_diag('pa_24') d, sift.status('pa_24') st" | tail -n 1)
check "unmarked HEAD PGD3 HAS_DIAG root reads cleanly without bit 48" test "$out" = "t|t|t|t"

# 4. Helper to retire structural pages while pinned at SIFT_F2_GATE_KLL_VIEW, then release and partially drain
retire_and_partial_drain() {
	local idx=$1 ceil=$2 rounds=$3
	local gate=7920
	local lock=$((gate + $(phase SIFT_F2_GATE_KLL_VIEW)))
	tap_tx_hold "$p" gate "SELECT pg_advisory_lock($lock)"
	sql "$p" "SET sift.test_phase_gate = $gate" "SELECT sift.approx_percentile('$idx', 'v', 1)" >/dev/null 2>&1 &
	local reader=$!
	tap_tx_wait_blocked "$p" || bail "quantile reader did not reach gate ($idx)"

	set_ceiling "$ceil"
	sql "$p" <<SQL >/dev/null || bail "retire compactions ($idx)"
DO \$\$
BEGIN
	FOR i IN 1..$rounds LOOP
		PERFORM sift._test_f2_compact('$idx', 1, NULL,
			ARRAY(SELECT part_gen FROM sift.parts('$idx') WHERE part_gen > 0));
	END LOOP;
END \$\$;
SQL
	tap_tx_release gate
	wait "$reader" || bail "reader failed ($idx)"
	catchup "$p" "$s" || bail "pre-drain catchup ($idx)"

	# Trigger a partial drain (batch of 64 entries)
	sql "$p" \
		"SELECT sift._test_f2_compact('$idx', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('$idx')))" >/dev/null || bail "partial drain ($idx)"
}

# 4a. Under ceiling 2.3: partial drain preserves legacy head == 0 and leaves bit 51 unset
retire_and_partial_drain col_23 2.3 200
out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 51)) = 0, c.minor <= 3,
	       q.nentries > 50, q.pad = 0,
	       (SELECT count(*) FROM sift.check('col_23', true)) = 0
	FROM public.meta_caps('col_23') c, public.fsm_struct_head_pad('col_23') q")
check "ceiling 2.3 partial drain keeps bit 51 unset and head == 0" test "$out" = "t|t|t|t|t"

# Re-stamp bit 48 via refresh under ceiling 2.4
set_ceiling 2.4
sql "$p" "INSERT INTO facts VALUES (3001, 1, 50)" "VACUUM facts" \
	"SELECT sift.merge('col_24', true)" "SELECT * FROM sift.maintain('pa_24')" >/dev/null || bail "refresh pa_24"
out=$(sql "$p" "SELECT (compat & (1::int8 << 48)) <> 0 FROM public.meta_caps('pa_24')")
check "refresh under ceiling 2.4 re-stamps bit 48" test "$out" = "t"

# 4b. Under ceiling 2.4: partial drain sets bit 51 before persisting nonzero head
retire_and_partial_drain col_24 2.4 300
out=$(sql "$p" "
	SELECT (c.compat & (1::int8 << 51)) <> 0, c.minor = 4,
	       q.nentries > 100, q.pad > 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0
	FROM public.meta_caps('col_24') c, public.fsm_struct_head_pad('col_24') q")
check "ceiling 2.4 partial drain sets bit 51 and persists nonzero head" test "$out" = "t|t|t|t|t"

# 5. Append-after-drain while head > 0 (leaving pending > SIFT_FSM_POOL_SPAN for test 9)
pad_before=$(sql "$p" "SELECT pad FROM public.fsm_struct_head_pad('col_24')")
sql "$p" <<'SQL' >/dev/null || bail "append-after-drain"
DO $$
BEGIN
	FOR i IN 1..2 LOOP
		PERFORM sift._test_f2_compact('col_24', 1, NULL,
			ARRAY(SELECT part_gen FROM sift.parts('col_24') WHERE part_gen > 0));
	END LOOP;
END $$;
SQL
out=$(sql "$p" "
	SELECT q.nentries > 0, q.pad > 0, (c.compat & (1::int8 << 51)) <> 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0
	FROM public.meta_caps('col_24') c, public.fsm_struct_head_pad('col_24') q")
check "append-after-drain with nonzero head ($pad_before) passes sift.check()" test "$out" = "t|t|t|t"

# 6. Existing unmarked HEAD FSM page (clear bit 51 while pad > 0) accepted cleanly during upgrade
out=$(sql "$p" "
	SELECT public.clear_meta_flags('col_24', (1::int8 << 51), 0);
	SELECT (c.compat & (1::int8 << 51)) = 0, q.pad > 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0
	FROM public.meta_caps('col_24') c, public.fsm_struct_head_pad('col_24') q" | tail -n 1)
check "unmarked HEAD FSM page with pad > 0 accepted cleanly without bit 51" test "$out" = "t|t|t"

# Catch up standby so replay floor advances, then next partial drain under ceiling 2.4 re-stamps bit 51
catchup "$p" "$s" || bail "catchup before bit 51 re-stamp"
sql "$p" "SELECT sift._test_f2_compact('col_24', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('col_24') WHERE part_gen > 0))" >/dev/null || bail "re-stamp bit 51"
out=$(sql "$p" "SELECT (compat & (1::int8 << 51)) <> 0 FROM public.meta_caps('col_24')")
check "subsequent partial drain under ceiling 2.4 re-stamps bit 51" test "$out" = "t"

# 7. Capability boundary & unsupported-capability refusal with ZERO false quarantine
check "upgrade accepts bit 48 and bit 51" test "$(sql "$p" "SELECT sift._test_f2_upgrade_format('col_24', 4, (1::int8 << 48) | (1::int8 << 51))")" = "2.4"
bad=$(sql "$p" "SELECT sift._test_f2_upgrade_format('col_24', 4, sift._test_f2_unallocated_compat_bit())" 2>&1 || true)
check "upgrade rejects an unallocated capability bit cleanly" bash -c "grep -qi 'unknown format capability' <<<\"\$1\"" _ "$bad"

sql "$p" "CREATE TABLE cap_sim (id int PRIMARY KEY, v int NOT NULL)" \
	"INSERT INTO cap_sim SELECT i, i FROM generate_series(1, 128) i" \
	"CREATE INDEX cap_sim_idx ON cap_sim USING sift_col (id, v)" \
	"SELECT public.set_meta_flags('cap_sim_idx', sift._test_f2_unallocated_compat_bit(), 0)" >/dev/null || bail "cap_sim setup"
refused=$(sql "$p" "SELECT count(*) FROM sift.check('cap_sim_idx', true)" 2>&1 || true)
check "unsupported capability bit refuses open cleanly (0A000)" bash -c "grep -qiE 'unsupported|feature|upgrade|compat' <<<\"\$1\"" _ "$refused"
qcnt=$(sql "$p" "SELECT count(*) FROM sift.quarantine")
check "zero false quarantine after unsupported-capability refusal ($qcnt)" test "$qcnt" = "0"
sql "$p" "DROP TABLE cap_sim" >/dev/null || bail "drop cap_sim"

# 8. Standby WAL replay parity before crash
catchup "$p" "$s" || bail "standby catchup before crash"
want=$(sql "$p" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "SET sift.enable_agg = off" \
	"SELECT count(*), sum(v) FROM facts")
s_got=$(sql "$s" "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM facts")
check "standby query parity before crash ($s_got)" test "$s_got" = "$want"
s_caps=$(sql "$s" "
	SELECT (p24.compat & (1::int8 << 48)) <> 0, (c24.compat & (1::int8 << 51)) <> 0,
	       (p23.compat & (1::int8 << 48)) = 0, (c23.compat & (1::int8 << 51)) = 0,
	       (SELECT count(*) FROM sift.check('pa_24', true)) = 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0
	FROM public.meta_caps('pa_24') p24, public.meta_caps('col_24') c24,
	     public.meta_caps('pa_23') p23, public.meta_caps('col_23') c23")
check "standby replays bit 48/51 and passes sift.check()" test "$s_caps" = "t|t|t|t|t|t"

# 9. Crash recovery on primary while bit 48 + bit 51 + nonzero head are active
crash "$p"
node_start "$p" || bail "restart primary after crash"

p_post=$(sql "$p" "
	SELECT (p24.compat & (1::int8 << 48)) <> 0, (c24.compat & (1::int8 << 51)) <> 0,
	       q.pad > 0,
	       (SELECT count(*) FROM sift.check('pa_24', true)) = 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0,
	       (SELECT count(*) FROM sift.check('pa_23', true)) = 0,
	       (SELECT count(*) FROM sift.check('col_23', true)) = 0,
	       (SELECT count(*) FROM sift.quarantine) = 0
	FROM public.meta_caps('pa_24') p24, public.meta_caps('col_24') c24,
	     public.fsm_struct_head_pad('col_24') q")
check "crash recovery preserves bit 48, bit 51, nonzero head, 0 check errors, 0 quarantine" test "$p_post" = "t|t|t|t|t|t|t|t"

p_got=$(sql "$p" "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM facts")
check "primary query parity after crash ($p_got)" test "$p_got" = "$want"

# 10. Full drain empties structural queue cleanly and replicates to standby
sql "$p" "SELECT sift._test_f2_reclaim('col_24')" "SELECT sift._test_f2_reclaim('col_23')" >/dev/null || bail "full reclaim"
catchup "$p" "$s" || bail "standby catchup after full drain"
p_end=$(sql "$p" "
	SELECT (SELECT struct_pending_blocks FROM sift.status('col_24')) = 0,
	       (SELECT struct_pending_blocks FROM sift.status('col_23')) = 0,
	       (SELECT count(*) FROM sift.check('col_24', true)) = 0,
	       (SELECT count(*) FROM sift.check('col_23', true)) = 0")
check "full drain empties structural queues and passes sift.check()" test "$p_end" = "t|t|t|t"
s_end=$(sql "$s" "
	SELECT (SELECT count(*) FROM sift.check('col_24', true)) = 0,
	       (SELECT count(*) FROM sift.check('pa_24', true)) = 0")
check "standby clean after post-crash full drain" test "$s_end" = "t|t"

finish
