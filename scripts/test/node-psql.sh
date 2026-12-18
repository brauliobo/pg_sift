#!/usr/bin/env bash
# Offline verification of fresh-session psql launchers (common.bash, docker.bash)
# and shared TAP result readers (sql.bash: parse_val, dbq, errors).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
base_tmp=${SIFT_TMP:-${TMPDIR:-$REPO}}
tmp=$(mktemp -d "$base_tmp/node-psql.XXXXXX") || exit 1
stub_tmp=
trap 'rm -rf "$tmp" ${stub_tmp:+"$stub_tmp"}' EXIT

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

cat >"$stub_bin/psql" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
log=${STUB_LOG:?}
pidfile=${STUB_PIDFILE:?}
n=0
[[ -f $pidfile ]] && read -r n <"$pidfile"
n=$((n + 1))
echo "$n" >"$pidfile"
{
	printf 'PGOPTIONS=%s\n' "${PGOPTIONS:-}"
	printf 'ARGC=%d\n' "$#"
	for a in "$@"; do
		printf 'ARG=%s\n' "$a"
	done
} >"$log.argv"
if [[ ! -t 0 ]]; then
	cat >"$log.stdin"
else
	: >"$log.stdin"
fi

on_error_stop=0
cmds=()
while (($#)); do
	case $1 in
		-v)
			[[ ${2:-} == ON_ERROR_STOP=1 ]] && on_error_stop=1
			shift 2
			;;
		-c)
			cmds+=("${2:-}")
			shift 2
			;;
		--command=*)
			cmds+=("${1#--command=}")
			shift
			;;
		*)
			shift
			;;
	esac
done

rc=0
if (( ${#cmds[@]} > 0 )); then
	for c in "${cmds[@]}"; do
		case $c in
			PID) echo "pid=$n" ;;
			WARN_STDERR) echo "out_line"; echo "stderr_diag" >&2 ;;
			FAIL_MIDDLE)
				echo "ERROR: middle failed" >&2
				rc=3
				(( on_error_stop )) && exit "$rc"
				;;
			*) echo "ran:$c" ;;
		esac
	done
else
	echo "stdin_pid=$n"
	cat "$log.stdin"
fi
exit "$rc"
EOF

cat >"$stub_bin/docker" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
log=${STUB_LOG:?}
{
	printf 'ARGC=%d\n' "$#"
	for a in "$@"; do
		printf 'ARG=%s\n' "$a"
	done
} >"$log.argv"
if [[ ! -t 0 ]]; then
	cat >"$log.stdin"
else
	: >"$log.stdin"
fi
for a in "$@"; do
	if [[ $a == *FAIL_MIDDLE* ]]; then
		echo "ERROR: docker middle failed" >&2
		exit 3
	fi
done
echo "docker_ok"
cat "$log.stdin"
EOF

chmod +x "$stub_bin/pg_config" "$stub_bin/psql" "$stub_bin/docker"

# Helper to run a snippet with common.bash (and optionally docker.bash) sourced. Its stdin is empty unless the
# snippet gives one: the psql stub reads a stdin that is not a tty, and an inherited open pipe never ends.
run_lib() {
	local mode=$1 body=$2
	env -i \
		PATH="$stub_bin:/usr/bin:/bin" \
		HOME="$tmp" \
		SIFT_TMP="$tmp/t" \
		SIFT_ROOT="$tmp/root" \
		SIFT_PORT=56100 \
		SIFT_NODES="$mode" \
		SIFT_DOCKER_NET="testnet" \
		STUB_LOG="$tmp/stub" \
		STUB_PIDFILE="$tmp/pid" \
		bash -c "
			. \"$REPO/test/t/lib/common.bash\"
			trap - EXIT
			$body
		" </dev/null
}

assert_eq() {
	local label=$1 got=$2 want=$3
	if [[ $got != "$want" ]]; then
		fail "$label: got=[$got] want=[$want]"
	fi
}

# 1. Standalone node_psql: -c, -v, -f, PGOPTIONS, socket, port, db
out=$(run_lib "" 'node_psql n1 -v foo=bar -f /dev/null -c "SELECT 1" -c "SELECT 2"')
rc=$?
assert_eq "standalone node_psql rc" "$rc" "0"
assert_eq "standalone node_psql out" "$out" $'ran:SELECT 1\nran:SELECT 2'
want_argv=$'PGOPTIONS=-c client_min_messages=warning\nARGC=21\nARG=-X\nARG=-At\nARG=-q\nARG=-v\nARG=ON_ERROR_STOP=1\nARG=-h\nARG='"$tmp/t/tap/n1/sock"$'\nARG=-p\nARG=56105\nARG=-U\nARG=postgres\nARG=-d\nARG=postgres\nARG=-v\nARG=foo=bar\nARG=-f\nARG=/dev/null\nARG=-c\nARG=SELECT 1\nARG=-c\nARG=SELECT 2'
assert_eq "standalone node_psql argv" "$(cat "$tmp/stub.argv")" "$want_argv"

# 2. Standalone node_psql: stdin heredoc with backslash commands, no --command=
out=$(run_lib "" 'node_psql n1 <<-"SQL"
	SELECT 1 \gset
	\echo hi
SQL')
rc=$?
assert_eq "stdin heredoc rc" "$rc" "0"
if grep -q -- '--command=' "$tmp/stub.argv"; then
	fail "stdin heredoc must not pass --command="
fi
assert_eq "stdin heredoc payload" "$(cat "$tmp/stub.stdin")" $'SELECT 1 \\gset\n\\echo hi'

# 3. Same-session commands vs fresh-backend PID identity
rm -f "$tmp/pid"
out=$(run_lib "" '
	p1=$(node_psql n1 -c PID -c PID)
	p2=$(node_psql n1 -c PID)
	p3=$(sql n1 PID PID)
	printf "%s|%s|%s\n" "${p1//$'\''\n'\''/,}" "$p2" "${p3//$'\''\n'\''/,}"
')
assert_eq "PID identity (same-session vs fresh)" "$out" "pid=1,pid=1|pid=2|pid=3,pid=3"

# 4. sql still converts positional queries to --command= and keeps empty-arg stdin
out=$(run_lib "" 'sql n1 "SELECT 1" "SELECT 2"')
assert_eq "sql rc" "$?" "0"
assert_eq "sql out" "$out" $'ran:SELECT 1\nran:SELECT 2'
if ! grep -qx 'ARG=--command=SELECT 1' "$tmp/stub.argv" || ! grep -qx 'ARG=--command=SELECT 2' "$tmp/stub.argv"; then
	fail "sql must convert positional queries to --command="
fi

out=$(run_lib "" 'sql n1 <<-"SQL"
	SELECT 42;
SQL')
assert_eq "sql stdin rc" "$?" "0"
if grep -q -- '--command=' "$tmp/stub.argv"; then
	fail "sql without queries must not pass --command="
fi
assert_eq "sql stdin payload" "$(cat "$tmp/stub.stdin")" "SELECT 42;"

# 5. Failing middle command: stops before third command, nonzero exit, stderr & pipefail & redirection
out=$(run_lib "" 'node_psql n1 -c "SELECT 1" -c FAIL_MIDDLE -c "SELECT 3"' 2>"$tmp/err")
rc=$?
assert_eq "node_psql failing middle rc" "$rc" "3"
assert_eq "node_psql failing middle stdout" "$out" "ran:SELECT 1"
assert_eq "node_psql failing middle stderr" "$(cat "$tmp/err")" "ERROR: middle failed"

out=$(run_lib "" 'sql n1 "SELECT 1" FAIL_MIDDLE "SELECT 3"' 2>"$tmp/err")
rc=$?
assert_eq "sql failing middle rc" "$rc" "3"
assert_eq "sql failing middle stdout" "$out" "ran:SELECT 1"

run_lib "" 'node_psql n1 -c FAIL_MIDDLE | cat' >/dev/null 2>&1
rc=$?
assert_eq "node_psql pipefail rc" "$rc" "3"

run_lib "" "node_psql n1 -c WARN_STDERR >\"$tmp/redir.out\" 2>\"$tmp/redir.err\""
assert_eq "redir stdout" "$(cat "$tmp/redir.out")" "out_line"
assert_eq "redir stderr" "$(cat "$tmp/redir.err")" "stderr_diag"

# 6. Pooled node: uses POOL_SOCK, SIFT_PORT, and POOL_DB[name]
out=$(run_lib "" 'POOL_DB[p1]=tap_pooled_p1; node_psql p1 -c "SELECT 1"')
assert_eq "pooled node_psql rc" "$?" "0"
if ! grep -qx "ARG=$tmp/t/sock" "$tmp/stub.argv" || ! grep -qx "ARG=56100" "$tmp/stub.argv" || ! grep -qx "ARG=tap_pooled_p1" "$tmp/stub.argv"; then
	fail "pooled node_psql wrong sock/port/db: $(cat "$tmp/stub.argv")"
fi

out=$(run_lib "" 'POOL_DB[p1]=tap_pooled_p1; sql p1 "SELECT 1"')
assert_eq "pooled sql rc" "$?" "0"
if ! grep -qx "ARG=tap_pooled_p1" "$tmp/stub.argv" || ! grep -qx "ARG=--command=SELECT 1" "$tmp/stub.argv"; then
	fail "pooled sql wrong db/command: $(cat "$tmp/stub.argv")"
fi

# 7. Docker mode: node_psql and sql route through docker exec -i with PGOPTIONS and container name
out=$(run_lib "docker" 'node_psql d1 -v x=1 -c "SELECT 1"')
assert_eq "docker node_psql rc" "$?" "0"
want_dargv=$'ARGC=21\nARG=exec\nARG=-i\nARG=-u\nARG=postgres\nARG=-e\nARG=PGOPTIONS=-c client_min_messages=warning\nARG=testnet-d1\nARG=psql\nARG=-X\nARG=-At\nARG=-q\nARG=-v\nARG=ON_ERROR_STOP=1\nARG=-U\nARG=postgres\nARG=-d\nARG=postgres\nARG=-v\nARG=x=1\nARG=-c\nARG=SELECT 1'
assert_eq "docker node_psql argv" "$(cat "$tmp/stub.argv")" "$want_dargv"

out=$(run_lib "docker" 'node_psql d1 <<-"SQL"
	SELECT 99;
SQL')
assert_eq "docker node_psql stdin rc" "$?" "0"
assert_eq "docker node_psql stdin payload" "$(cat "$tmp/stub.stdin")" "SELECT 99;"

out=$(run_lib "docker" 'sql d1 "SELECT 1" "SELECT 2"')
assert_eq "docker sql rc" "$?" "0"
if ! grep -qx "ARG=--command=SELECT 1" "$tmp/stub.argv" || ! grep -qx "ARG=--command=SELECT 2" "$tmp/stub.argv"; then
	fail "docker sql must pass --command= args"
fi

run_lib "docker" 'node_psql d1 -c FAIL_MIDDLE' >/dev/null 2>"$tmp/err"
assert_eq "docker failing middle rc" "$?" "3"
assert_eq "docker failing middle stderr" "$(cat "$tmp/err")" "ERROR: docker middle failed"

# 8. Shared reader helpers in sql.bash: parse_val, dbq, errors
out=$(run_lib "" '
	blob=$'\''k1|first\nk1_extra|wrong\nk1|last\nempty|\n'\''
	printf "last=%s\n" "$(parse_val k1 "$blob")"
	printf "empty=%s\n" "$(parse_val empty "$blob")"
	printf "absent=%s\n" "$(parse_val missing "$blob")"
	printf "prefix=%s\n" "$(parse_val k1_extra "$blob")"
')
assert_eq "parse_val cases" "$out" $'last=last\nempty=\nabsent=\nprefix=wrong'

out=$(run_lib "" '
	S=("-h" "/sock/x" "-p" "56109" "-U" "postgres")
	dbq target_db "SELECT 1" "SELECT 2"
')
assert_eq "dbq rc" "$?" "0"
assert_eq "dbq out" "$out" $'ran:SELECT 1\nran:SELECT 2'
if ! grep -qx "ARG=-h" "$tmp/stub.argv" || ! grep -qx "ARG=/sock/x" "$tmp/stub.argv" || \
   ! grep -qx "ARG=-d" "$tmp/stub.argv" || ! grep -qx "ARG=target_db" "$tmp/stub.argv" || \
   ! grep -qx "ARG=--command=SELECT 1" "$tmp/stub.argv" || ! grep -qx "ARG=--command=SELECT 2" "$tmp/stub.argv"; then
	fail "dbq argv mismatch: $(cat "$tmp/stub.argv")"
fi

out=$(run_lib "" '
	S=("-h" "/sock/x" "-p" "56109" "-U" "postgres")
	dbq target_db "SELECT 1" FAIL_MIDDLE "SELECT 3"
' 2>"$tmp/err")
assert_eq "dbq failing middle rc" "$?" "3"
assert_eq "dbq failing middle stdout" "$out" "ran:SELECT 1"

out=$(run_lib "" '
	c0=$(errors <<<$'\''WARNING: ok\nNOTICE: ok\nplain error\n'\'')
	c1=$(errors <<<$'\''ERROR: boom\n'\'')
	c2=$(errors <<<$'\''pg_restore: error: could not execute query\n'\'')
	c3=$(errors <<<$'\''NOTICE: hi\nERROR: one\npg_restore: error: two\nERROR: three\n'\'')
	printf "%s,%s,%s,%s\n" "$c0" "$c1" "$c2" "$c3"
')
assert_eq "errors counts" "$out" "0,1,1,3"

# 9. A caller's stdin that stays open (a pipe whose writer never closes it) does not reach the commands
mkfifo "$tmp/open"
exec {open}<>"$tmp/open"
out=$(run_lib "" "if [[ /dev/stdin -ef '$tmp/open' ]]; then echo inherited; exit 1; fi; node_psql n1 -c 'SELECT 1'" <&"$open")
assert_eq "open caller stdin" "$out" "ran:SELECT 1"
exec {open}<&-

(( bad == 0 )) || exit 1
echo "node-psql: ok"
