((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Sessions that hold a lock or a transaction while a test works against them, shared by the shell TAP tests (sourced by common.bash, which releases
# every holder when the script ends). NODE is a node of common.bash.
declare -A TAP_TX_PID=() TAP_TX_DIR=()

# tap_tx_hold NODE NAME STATEMENT: a session of NODE that runs STATEMENT (the lock or the transaction to hold) and stays until tap_tx_release NAME; it has run when this returns
tap_tx_hold() {
	local node=$1 name=$2 d
	d=$(dir "$node")
	rm -f "$d/held.$name" "$d/release.$name"
	(sess_unshare
	 { echo "$3;"; echo "\\! touch '$d/held.$name'"; echo "\\! while [ ! -e '$d/release.$name' ]; do sleep 0.05; done"; } | sql "$node") >/dev/null 2>&1 &
	TAP_TX_PID[$name]=$! TAP_TX_DIR[$name]=$d
	wait_for "[[ -e $d/held.$name ]]" 60 || bail "the holder $name did not start on $node"
}

# tap_tx_blocked NODE [N [LOCKTYPE]]: at least N (1) sessions of NODE wait for a lock of LOCKTYPE (advisory)
tap_tx_blocked() { [[ $(sql "$1" "SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = '${3:-advisory}'") -ge ${2:-1} ]]; }

# tap_tx_wait_blocked NODE [N [LOCKTYPE]]: waits until tap_tx_blocked holds
tap_tx_wait_blocked() { wait_for "tap_tx_blocked $1 ${2:-1} ${3:-advisory}" 60; }

# tap_tx_release NAME: lets the holder NAME go and waits for it
tap_tx_release() {
	touch "${TAP_TX_DIR[$1]}/release.$1"
	wait "${TAP_TX_PID[$1]}"
	unset "TAP_TX_PID[$1]" "TAP_TX_DIR[$1]"
}

tap_tx_release_all() { local name; for name in "${!TAP_TX_PID[@]}"; do tap_tx_release "$name"; done; }

# Consecutive checks alternate between the lookup gate and the gate of its fresh plan.
# Truncate a reused output log before the caller forks its background reader so locate_publish cannot match a stale ^refs= line before the child opens its redirection.
locate_hold() {
	locate_first=$((G + $(phase "$2")))
	locate_again=$((G + $(phase SIFT_F2_GATE_LOCATE_AGAIN)))
	[[ -z ${3:-} ]] || : >"$3"
	tap_tx_hold "$1" first "SELECT pg_advisory_lock($locate_first)"
	tap_tx_hold "$1" again "SELECT pg_advisory_lock($locate_again)"
}

locate_waiting() {
	[[ $(sql "$1" "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = $2 AND objsubid = 1 AND NOT granted") == 1 ]]
}

# A zero-length scope edit publishes a directory without changing any row or tail.
locate_burst() {
	local node=$1 rel=$2 n=$3 before version="SELECT manifest_version FROM sift._test_f2_meta('$2')"
	before=$(sql "$node" "$version") || bail "read version"
	sql "$node" "SELECT sift._test_f2_scopes('$rel', 0, 0) FROM generate_series(1, $n)" >/dev/null || bail "publish"
	check "$rel advances by $n unrelated publications" test "$(sql "$node" "$version")" = "$((before + n))"
}

locate_progress() {
	awk -v complete="${2:-0}" '
		/sift locate restart/ {if (++attempt > 1) exit 1}
		/sift locate: found=/ {if (!index($0, "tid_requests=" (1 + attempt) " ")) exit 1; attempt=0; done++}
		END {if (complete && (attempt || !done)) exit 1}' "$1"
}

locate_publish() {
	local node=$1 rel=$2 n=$3 log=$4 move=${5:-} count=0
	while true; do
		wait_for "grep -q '^refs=' '$log' || locate_waiting $node $locate_first" 30 || bail "lookup: $(tail -20 "$log")"
		grep -q '^refs=' "$log" && break
		locate_progress "$log" || bail "$rel restarted the same lookup twice"
		locate_burst "$node" "$rel" "$n"
		((count += 1))
		tap_tx_release first
		wait_for "grep -q '^refs=' '$log' || locate_waiting $node $locate_again" 30 || bail "publication: $(tail -20 "$log")"
		tap_tx_hold "$node" first "SELECT pg_advisory_lock($locate_first)"
		grep -q '^refs=' "$log" && break
		if [[ -n $move ]]; then
			check "$rel moves during the protected lookup" "$move"
			move=
		else
			locate_burst "$node" "$rel" "$n"
		fi
		tap_tx_release again
		tap_tx_hold "$node" again "SELECT pg_advisory_lock($locate_again)"
	done
	tap_tx_release first
	tap_tx_release again
	check "$rel reached the gated version check" test "$count" -gt 0
	[[ -z $move ]] || bail "$rel missed the movement control"
}

locate_check() {
	local log=$1 tag=$2 restarts builds requests=${4:-2}
	[[ $tag != *" 0" ]] || requests=1
	restarts=$(grep -c 'sift locate restart' "$log")
	builds=$(grep -c 'sift locate index build' "$log")
	check "$tag: $restarts restarts over all lookups, at most one each" locate_progress "$log" 1
	if [[ $tag != *compact && $tag != *fold ]]; then
		check "$tag: $builds index builds for unrelated publications" test "$builds" -eq "${5:-1}"
	fi
	check "$tag releases granules and buffer pins" grep -qx 'refs=0|pins=0' "$log"
	check "$tag reports the requested lookup" grep -q "sift locate: found=${3:-1} tid_requests=${4:-$requests} " "$log"
	check "$tag reports block activity without sleeping or writing" awk '/sift locate: found=/ &&
		!/granules=[0-9]+ blocks=[0-9]+ sleeps=0 hits=[0-9]+ reads=[0-9]+ dirtied=0 written=0 temp_read=0 temp_written=0 wal=0$/ {exit 1}' "$log"
	awk '/sift locate: found=/ {for(i=1;i<=NF;i++) if(split($i,f,"=")==2) sums[f[1]]+=f[2]}
		END {printf "# locate"; for(i in sums) printf " %s=%d",i,sums[i]; print ""}' "$log"
}

locate_probes() {
	sql "$1" "CREATE EXTENSION pg_buffercache" \
		"CREATE FUNCTION locate_refs() RETURNS bigint AS 'pg_sift', 'sift_test_f2_gcache_refs' LANGUAGE C" \
		"CREATE FUNCTION locate_pins(regclass) RETURNS bigint LANGUAGE SQL AS
		'SELECT coalesce(sum(pinning_backends), 0) FROM pg_buffercache WHERE relfilenode = pg_relation_filenode(\$1)
		 AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())'" >/dev/null || bail "install pin probes"
}

locate_cancel_waiter() {
	local node=$1 log=$2
	wait_for "locate_waiting $node $locate_first" 30 || bail "gate: $(tail -20 "$log")"
	check "cancel the lookup at $locate_first" test "$(sql "$node" "SELECT pg_cancel_backend(pid) FROM pg_locks
		WHERE locktype = 'advisory' AND objid = $locate_first AND objsubid = 1 AND NOT granted")" = t
	wait_for "grep -q '57014: canceling statement due to user request' '$log'" 30 || bail "cancel: $(tail -20 "$log")"
	tap_tx_release first
	tap_tx_release again
}

locate_cancel() {
	local node=$1 rel=$2 phase=$3 query=$4 result=$5 log="$(dir "$1")/rollback.out"
	locate_hold "$node" "$phase"
	sess_open "$node" rollback
	sess_say rollback "\set VERBOSITY verbose"
	sess_say rollback "SET enable_seqscan = off; BEGIN; SAVEPOINT undo; SET LOCAL sift.test_phase_gate = $G; $query;"
	locate_cancel_waiter "$node" "$log"
	sess_say rollback "ROLLBACK TO undo; SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins('$rel'); $query; ROLLBACK;"
	sess_close rollback
	check "$phase releases pins on subtransaction rollback" grep -qx 'refs=0|pins=0' "$log"
	check "$phase reuses the same backend and row" test "$(tail -1 "$log")" = "$result"
}
