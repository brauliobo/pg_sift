#!/usr/bin/env bash
# A custom node hands its rescan to its children through sift_agg_rescan_child / sift_agg_rescan_propagate (src/agg/rescan.h): the child takes the changed parameters of the node and
# rescans now, or on its next ExecProcNode when they change it. A node that does it by hand forgets one of the two (a stale child replays its rows, or a child rescans twice). This fails on
# an UpdateChangedParamSet call in src/ other than the helper's own (src/agg/source_rel.c): call the helper, and make it say what the node needs.
#   scripts/check/rescan.sh [DIR]   check the tree under DIR (default: the repo)
#   scripts/check/rescan.sh --selftest   a call is found, the helper's and a comment are not
set -uo pipefail
scan() { # DIR [SOURCE_DIR]
	(cd "$1" && grep -rnE --include='*.c' --include='*.h' '\bUpdateChangedParamSet\(' "${2:-src}" | grep -vE '/(agg/(source_rel|inset/keys_host)|host_pg/agg_exec_pg_host)\.c:' | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(/?\*|//)')
}
if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d) && trap 'rm -rf "$d"' EXIT
	mkdir -p "$d/tree/agg" "$d/tree/bm25"
	printf '%s\n' 'UpdateChangedParamSet(child, node->chgParam);' >"$d/tree/agg/source_rel.c"
	printf '%s\n' 'sift_agg_rescan_propagate(node);' ' * UpdateChangedParamSet(child, chg) is the helper'"'"'s' >"$d/tree/bm25/ok.c"
	[[ -z $(scan "$d" tree) ]] || { echo "FAIL: the helper, a call of it or a comment is reported: $(scan "$d" tree)"; exit 1; }
	printf '%s\n' '	if (node->ss.ps.chgParam != NULL)' '		UpdateChangedParamSet(child, node->ss.ps.chgParam);' >"$d/tree/bm25/mutant.c"
	[[ $(scan "$d" tree) == 'tree/bm25/mutant.c:2:'* ]] || { echo "FAIL: a rescan by hand is not found"; exit 1; }
	echo "rescan selftest ok"; exit 0
fi
bad=$(scan "${1:-$(cd "$(dirname "$0")/../.." && pwd)}")
if [[ -n $bad ]]; then
	echo "FAIL: a node rescans its child by hand; call sift_agg_rescan_child or sift_agg_rescan_propagate (src/agg/rescan.h), extending it if the node needs more:"
	sed 's/^/  /' <<<"$bad"
	exit 1
fi
echo "rescan: every node rescans its children through sift_agg_rescan_child"
