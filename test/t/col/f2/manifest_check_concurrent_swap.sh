#!/usr/bin/env bash
# Deterministic test: sift.check(..., true) holds a pinned manifest view across
# packed ownership verification so a concurrent manifest swap cannot fail it
# with "manifest changed during packed ownership verification".
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 4
GATE=$((6700 + 145))
node_init mcs 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_phase_gate = 6700"
node_start mcs || bail "start failed"

sql mcs "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "extension failed"

node_psql mcs <<'SQL' >/dev/null || bail "fixture setup failed"
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE items (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric float8 NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO items
SELECT i, 1 + (i % 64), timestamptz '2024-01-01 00:00:00+00' + ((i % 365) * interval '1 day'), (i % 16) * 0.5
FROM generate_series(1, 2000) i;
CREATE INDEX items_idx ON items
	USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, event_date', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) items;
SQL

# Hold the SIFT_F2_GATE_MANIFEST_CHECK_OWNERS advisory lock gate.
W=$(dir mcs)
sess_open mcs gate
sess_say gate "SELECT pg_advisory_lock($GATE); SELECT 'gate_held';"
wait_for "grep -q 'gate_held' '$W/gate.out'" 10 || bail "gate lock not acquired"

out_a="$W/check.out"
err_a="$W/check.err"
out_b="$W/swap.out"
err_b="$W/swap.err"

# Session A: run sift.check('items_idx', true); it pauses at SIFT_F2_GATE_MANIFEST_CHECK_OWNERS.
(
	sql mcs "SELECT count(*) FROM sift.check('items_idx', true)" >"$out_a" 2>"$err_a"
) &
pid_a=$!

wait_for "[[ \$(sql mcs \"SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $GATE\") -ge 1 ]]" 15 \
	|| bail "check session did not reach gate $GATE"

# Session B: trigger a manifest swap via INSERT + sift.promote().
(
	node_psql mcs <<'SQL' >"$out_b" 2>"$err_b"
SET sift.test_limits = 'f2_granule_rows=512';
INSERT INTO items
SELECT 10000 + i, 1 + (i % 64), timestamptz '2024-01-01 00:00:00+00' + ((i % 365) * interval '1 day'), (i % 16) * 0.5
FROM generate_series(1, 1000) i;
SELECT sift.promote('items_idx');
SQL
) &
pid_b=$!

# Wait until Session B has either finished (race window was open) or is blocked
# waiting on a lock held by Session A.
wait_for "! kill -0 $pid_b 2>/dev/null || [[ \$(sql mcs \"SELECT count(*) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND wait_event_type IN ('LWLock','Lock','BufferPin') AND wait_event <> 'advisory'\") -ge 1 ]]" 15 \
	|| bail "swap session neither finished nor blocked"

# Release the gate so Session A completes packed ownership verification.
sess_say gate "SELECT pg_advisory_unlock($GATE); SELECT 'gate_released';"
wait_for "grep -q 'gate_released' '$W/gate.out'" 10 || bail "gate unlock failed"
sess_close gate

wait "$pid_a"
rc_a=$?
wait "$pid_b"
rc_b=$?

check_out=$(cat "$out_a" 2>/dev/null || true)
check_err=$(cat "$err_a" 2>/dev/null || true)
swap_err=$(cat "$err_b" 2>/dev/null || true)

check "sift.check('items_idx', true) succeeded across concurrent manifest swap (rc=$rc_a err=${check_err:-none})" \
	test "$rc_a" -eq 0
check "sift.check('items_idx', true) returned 0 issues (got ${check_out:-empty})" \
	test "$check_out" = "0"
check "concurrent manifest swap succeeded (rc=$rc_b err=${swap_err:-none})" \
	test "$rc_b" -eq 0
check "postgres.log has no manifest-changed error" \
	bash -c "! grep -q 'manifest changed during packed ownership verification' '$(dir mcs)/postgres.log'"

node_stop mcs
finish
