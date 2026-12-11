#!/usr/bin/env bash
# The partition, slab flush and compaction locks of pg_sift are advisory lock tags (core/part_lock.h), no page locks: a shell test that waits for a page lock wait event or counts
# "Lock on page" lines of log_lock_waits to see a writer wait for a partition sees nothing, and its check passes without testing anything. A test names the lock it waits for
# as sift.locks does, with sift_lock_waits or sift_lock_log_re (test/t/lib/common.bash), which cover the advisory tags and the page locks pg_sift still takes.
#   scripts/check/tap-part-locks.sh [--selftest]
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1
PAT="wait_event *= *'page'|Lock on page "

check() { # FILE...: the lines that match a pg_sift lock wait as a page lock
	grep -nHE "$PAT" "$@" | grep -vE '^[^:]+:[0-9]+:[[:space:]]*#' |
		sed 's|$| <- the partition locks are advisory tags: name the lock with sift_lock_waits or sift_lock_log_re (test/t/lib/common.bash) instead of a page lock|'
}
if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d "${TMPDIR:-/tmp}/check-tap-part-locks.XXXXXX") && trap 'rm -rf "$d"' EXIT
	printf '%s\n' "waiting() { sql n \"SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'page'\"; }" \
		"STALLS=\$(awk '/still waiting for ShareLock on page 3 of relation/' log)" "awk '/Lock on page [0-9]+ of relation/' log" >"$d/a.sh"
	printf '%s\n' "# a wait_event = 'page' in a comment" "sift_lock_waits n 'slab flush' DELETE" "SELECT count(*) FROM pg_locks WHERE locktype = 'page'" >"$d/b.sh"
	got=$(check "$d/a.sh" "$d/b.sh")
	[[ $(grep -c "^$d/a.sh:" <<<"$got") == 3 ]] || { echo "selftest: a page-lock wait was not refused: $got"; exit 1; }
	! grep -q "^$d/b.sh:" <<<"$got" || { echo "selftest: a named lock or a row lock was refused: $got"; exit 1; }
	echo "check-tap-part-locks: selftest ok"
	exit 0
fi
mapfile -t files < <(git ls-files test/t)
out=$(check "${files[@]}")
[[ -z $out ]] || { echo "$out"; exit 1; }
echo "check-tap-part-locks: ok, no test waits for a partition lock as a page lock (${#files[@]} files)"
