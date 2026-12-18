#!/usr/bin/env bash
# Offline verification of TAP rendezvous helpers (common.bash, conc.bash):
# prompt failure on missed markers or early child exit, session ownership and
# identity-scoped release while unrelated sleepers survive, race() setup waits
# vs legitimate immediate errors, and database-scoped lock checks.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
base_tmp=${SIFT_TMP:-${TMPDIR:-/dev/shm}}
[[ -d $base_tmp ]] || base_tmp=$REPO
tmp=$(mktemp -d "$base_tmp/tap-rendezvous.XXXXXX") || exit 1
stub_tmp=
unrelated_pid=
cleanup_self() {
	[[ -n $unrelated_pid ]] && kill "$unrelated_pid" 2>/dev/null && wait "$unrelated_pid" 2>/dev/null || true
	rm -rf "$tmp" ${stub_tmp:+"$stub_tmp"}
}
trap cleanup_self EXIT

bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

stub_bin=$tmp/bin
mkdir -p "$stub_bin" "$tmp/pg" "$tmp/root" "$tmp/t/tap/n1" "$tmp/t/sock"
printf '#!/usr/bin/env bash\nexit 0\n' >"$stub_bin/.exec-probe"
chmod +x "$stub_bin/.exec-probe"
if ! "$stub_bin/.exec-probe" 2>/dev/null; then
	stub_tmp=$(mktemp -d) || exit 1
	stub_bin=$stub_tmp
fi
rm -f "$tmp/bin/.exec-probe"
echo 5 >"$tmp/t/tap/n1/offset"

cat >"$stub_bin/pg_config" <<EOF
#!/usr/bin/env bash
case \${1:-} in
	--version) echo "PostgreSQL 18.0" ;;
	*) echo "$tmp/pg" ;;
esac
EOF

# Stub psql that handles both --command=... queries and stdin scripts (including \! shell escapes and \echo).
cat >"$stub_bin/psql" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
mode=${STUB_MODE:-normal}
log=${STUB_LOG:?}
cmds=()
while (($#)); do
	case $1 in
		--command=*) cmds+=("${1#--command=}"); shift ;;
		-c) cmds+=("${2:-}"); shift 2 ;;
		*) shift ;;
	esac
done

if (( ${#cmds[@]} > 0 )); then
	for c in "${cmds[@]}"; do
		printf '%s\n' "$c" >>"$log.queries"
		case $c in
			*"pg_stat_activity"*"application_name = 'rb'"*"wait_event_type = 'Lock'"*)
				echo "${STUB_RB_LOCKED:-0}"
				;;
			*"pg_stat_activity"*"application_name = 'rb'"*)
				echo "${STUB_RB_UP:-1}"
				;;
			*"pg_locks"*)
				echo "${STUB_LOCK_COUNT:-1}"
				;;
			*)
				echo "1"
				;;
		esac
	done
	exit 0
fi

# Stdin mode (used by tap_tx_hold and sess_open)
if [[ $mode == hold_die ]]; then
	echo "ERROR: simulated holder failure" >&2
	exit 1
fi

while IFS= read -r line; do
	printf '%s\n' "$line" >>"$log.stdin"
	case $line in
		*"SELECT pg_backend_pid();"*)
			echo "$$"
			;;
		*"application_name = 'ra'"*)
			if [[ $mode == race_ra_die ]]; then
				echo "FATAL: simulated ra crash" >&2
				exit 1
			fi
			echo "done"
			;;
		*"application_name = 'rb'"*)
			if [[ $mode == race_rb_die_setup ]]; then
				echo "FATAL: simulated rb setup crash" >&2
				exit 1
			fi
			;;
		*"SIMULATE_IMMEDIATE_ERR"*)
			echo "ERROR: duplicate key value violates unique constraint"
			echo "done"
			;;
		*"SIMULATE_RB_DIE"*)
			echo "FATAL: simulated rb crash" >&2
			exit 1
			;;
		*"\\echo "*)
			echo "${line#*\\echo }"
			;;
		"\\! "*)
			eval "${line#\\! }"
			;;
		*"SESS_EARLY_EXIT"*)
			echo "ERROR: session died before marker" >&2
			exit 1
			;;
	esac
done
exit 0
EOF
chmod +x "$stub_bin/pg_config" "$stub_bin/psql"

run_lib() {
	local mode=$1 body=$2
	rm -f "$tmp/stub.queries" "$tmp/stub.stdin"
	env -i \
		PATH="$stub_bin:/usr/bin:/bin" \
		HOME="$tmp" \
		SIFT_TMP="$tmp/t" \
		SIFT_ROOT="$tmp/root" \
		SIFT_PORT=56100 \
		STUB_MODE="$mode" \
		STUB_LOG="$tmp/stub" \
		STUB_RB_UP="${STUB_RB_UP:-1}" \
		STUB_RB_LOCKED="${STUB_RB_LOCKED:-0}" \
		bash -c "
			. \"$REPO/test/t/lib/common.bash\"
			$body
		"
}

# 1. tap_tx_hold must fail promptly when child exits early without creating marker
out=$(timeout 3 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib hold_die 'tap_tx_hold n1 bad \"SELECT 1\"'" 2>&1)
rc=$?
if (( rc == 124 )); then
	fail "tap_tx_hold hung until timeout instead of failing promptly on early child exit"
elif (( rc == 0 )); then
	fail "tap_tx_hold succeeded despite early child exit"
elif [[ $out != *"simulated holder failure"* ]]; then
	fail "tap_tx_hold failure omitted child error output: $out"
fi

# 2. tap_tx_release releases only its owned holder while an unrelated identical sleeper survives
sleep 300 &
unrelated_pid=$!
out=$(timeout 5 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib normal '
	trap - EXIT
	tap_tx_hold n1 gate \"SELECT pg_advisory_lock(42)\"
	hpid=\${TAP_TX_PID[gate]}
	pgpid=\$(tap_tx_pgpid gate 2>/dev/null || true)
	tap_tx_release gate
	[[ ! -v TAP_TX_PID[gate] ]] || { echo \"FAIL_UNSET\"; exit 1; }
	! kill -0 \"\$hpid\" 2>/dev/null || { echo \"FAIL_ALIVE\"; exit 1; }
	echo \"OK pgpid=\$pgpid\"
'" 2>&1)
rc=$?
if (( rc != 0 )) || [[ $out != OK* ]]; then
	fail "tap_tx_hold/release failed (rc=$rc): $out"
fi
if ! kill -0 "$unrelated_pid" 2>/dev/null; then
	fail "unrelated sleeper was terminated by tap_tx_release"
fi
kill "$unrelated_pid" 2>/dev/null && wait "$unrelated_pid" 2>/dev/null || true
unrelated_pid=

# 3. race() fails promptly when ra dies early without printing done (no 60s hang, no silent pass)
out=$(timeout 3 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib race_ra_die 'race n1 \"SELECT 1\" \"SELECT 2\"'" 2>&1)
rc=$?
if (( rc == 124 )); then
	fail "race() hung until timeout when ra exited early without marker"
elif (( rc == 0 )); then
	fail "race() silently succeeded when ra exited early without marker"
fi

# 4. race() keeps legitimate immediate SQL errors distinct from a missed rendezvous
out=$(timeout 5 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib normal '
	trap - EXIT
	race n1 \"SELECT 1\" \"SIMULATE_IMMEDIATE_ERR\"
	echo \"WAITED=\$RACE_WAITED\"
	grep -q \"duplicate key\" \"\$(dir n1)/rb.out\" || exit 2
'" 2>&1)
rc=$?
if (( rc != 0 )) || [[ $out != *"WAITED=0"* ]]; then
	fail "race() did not preserve legitimate immediate SQL error (rc=$rc): $out"
fi

# 5. race() fails promptly when rb dies early without blocking or printing done
out=$(timeout 3 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib normal 'race n1 \"SELECT 1\" \"SIMULATE_RB_DIE\"'" 2>&1)
rc=$?
if (( rc == 124 )); then
	fail "race() hung until timeout when rb died early"
elif (( rc == 0 )); then
	fail "race() silently succeeded when rb died early"
fi

# 6. cleanup on bail releases owned sess_open sessions (no orphaned psql child)
pidfile=$tmp/sess_child.pid
out=$(timeout 5 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin' pidfile='$pidfile'; run_lib normal '
	sess_open n1 orphan
	echo \"\${SESS_PID[orphan]}\" >\"$pidfile\"
	bail \"intentional bail\"
'" 2>&1)
if [[ -s $pidfile ]]; then
	spid=$(cat "$pidfile")
	if kill -0 "$spid" 2>/dev/null; then
		kill "$spid" 2>/dev/null || true
		fail "cleanup after bail left sess_open child $spid alive"
	fi
else
	fail "sess_open test did not record child pid"
fi

# 7. sess_wait succeeds on marker and fails promptly on early child exit
out=$(timeout 3 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib normal '
	trap - EXIT
	sess_open n1 ok_s
	sess_say ok_s \"\\\\echo READY_OK\"
	sess_wait ok_s \"^READY_OK\\\$\" 10 || { echo \"FAIL_OK\"; exit 1; }
	sess_close ok_s
	sess_open n1 die_s
	sess_say die_s \"SESS_EARLY_EXIT\"
	if sess_wait die_s \"^NEVER\\\$\" 60; then
		echo \"FAIL_DIE_PASSED\"
		exit 1
	fi
	sess_close die_s >/dev/null 2>&1 || true
	echo \"SESS_WAIT_OK\"
'" 2>&1)
rc=$?
if (( rc != 0 )) || [[ $out != *"SESS_WAIT_OK"* ]]; then
	fail "sess_wait behavior failed (rc=$rc): $out"
fi

# 8. tap_tx_blocked scopes to current_database() and optional objid
out=$(timeout 5 bash -c "$(declare -f run_lib); REPO='$REPO' tmp='$tmp' stub_bin='$stub_bin'; run_lib normal '
	trap - EXIT
	tap_tx_blocked n1 1 advisory 7042
'" 2>&1)
if ! grep -q "datname = current_database()" "$tmp/stub.queries" 2>/dev/null; then
	fail "tap_tx_blocked query is not scoped to current_database(): $(cat "$tmp/stub.queries" 2>/dev/null)"
fi
if ! grep -q "objid = 7042" "$tmp/stub.queries" 2>/dev/null; then
	fail "tap_tx_blocked did not filter by objid when given: $(cat "$tmp/stub.queries" 2>/dev/null)"
fi

if (( bad )); then
	exit 1
fi
echo "tap-rendezvous selftest ok (8 cases)"
