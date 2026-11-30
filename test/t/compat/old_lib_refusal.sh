#!/usr/bin/env bash
# The refusal path of the table write path and the upgrade path from 3.0.1: a sift_table that has had rows with their own versions (unfrozen groups, column format 1.4,
# on-disk format 1.3) is refused with a format error, and returns no row, by a server that loads the older library (3.0.1, built from
# the repository by scripts/compat/old-lib.sh and kept in the build cache of old-lib-check.sh). Skipped when that library cannot be built here:
# no v3.0.1 in the repository, or PostgreSQL 17 (no extension_control_path to hold two builds).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

REPO=${SIFT_REPO:?}
parent="$TAPDIR/old-lib-parent"
rm -rf "$parent"
mkdir -p "$parent$(pg_config --pkglibdir)" "$parent$(pg_config --sharedir)/extension"
files=("$parent/.flavor" "$parent$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$parent$(pg_config --sharedir)/extension/pg_sift.control")
for file in "${files[@]}"; do echo current-testing-install >"$file"; done
before=$("$REPO/scripts/build/sha256.sh" "${files[@]}")
root=$(SIFT_ROOT="$parent" "$REPO/scripts/compat/old-lib.sh" build)
rc=$?
if ((rc == 77)); then echo '1..0 # SKIP older library unavailable'; exit 0; fi
((rc == 0)) || bail 'released build failed'
check 'released build preserves the inherited install' test "$("$REPO/scripts/build/sha256.sh" "${files[@]}")" == "$before"
check 'released build returns its private root' test "$root" != "$parent"
check 'released root contains its flavor' test -f "$root/.flavor"
check 'released root contains its library' test -f "$root$(pg_config --pkglibdir)/pg_sift$DLSUFFIX"
check 'released root contains its control file' test -f "$root$(pg_config --sharedir)/extension/pg_sift.control"
((NFAIL == 0)) || bail 'released install escaped its root'
rm -rf "$parent"

export SIFT_INITDB_TEMPLATE=${SIFT_INITDB_TEMPLATE:-$TAPDIR/old-lib-template}
[[ -d $SIFT_INITDB_TEMPLATE ]] || "$REPO/scripts/pgtest.sh" initdb-template "$SIFT_INITDB_TEMPLATE" ||
	bail 'creating the cluster template failed'
old_lib_report() {
	local label=$1 rc=$2 line
	out=$(<"$TAPDIR/old-lib-$label.out")
	rm "$TAPDIR/old-lib-$label.out"
	if ((rc == 77)); then diag "$out"; return 77; fi
	while IFS= read -r line; do
		case $line in
			"PASS "*) ok "$label: ${line#PASS }" ;;
			"FAIL "*) not_ok "$label: ${line#FAIL }" ;;
			*) [[ -z $line ]] || diag "$line" ;;
		esac
	done <<<"$out"
	((rc == 0)) || not_ok "$label: old library check exited $rc"
	[[ $out =~ (^|$'\n')(PASS|FAIL)\  ]] || not_ok "$label: old library check produced no result"
}

jobs=${SIFT_MAKE_JOBS:-4}
((jobs <= 4)) || jobs=4
workers=$(( CORES < jobs ? CORES : jobs ))
labels=() pids=()
old_lib() {
	local label=$1 mode=$2
	shift 2
	# Each postmaster listens only in its own Unix socket directory.
	env "SIFT_TMP=$TAPDIR/old-lib-$label" "SIFT_MAKE_JOBS=$((jobs / workers))" \
		"$@" "$REPO/scripts/compat/old-lib.sh" "$mode" >"$TAPDIR/old-lib-$label.out" 2>&1 &
	labels+=("$label")
	pids+=("$!")
	if ((${#pids[@]} == workers)); then old_lib_drain; fi
}
old_lib_drain() {
	local i rc
	for i in "${!pids[@]}"; do
		rc=0
		wait "${pids[i]}" || rc=$?
		old_lib_report "${labels[i]}" "$rc" || [[ ${labels[i]} != run ]] || bail "the cached library became unavailable"
	done
	labels=() pids=()
}

old_lib run run
old_lib upgrade upgrade
if [[ -n ${SIFT_OLD_DIR:-} ]]; then export SIFT_OLD_CACHE=${SIFT_OLD_CACHE:-$SIFT_OLD_DIR/refs}; fi
unset SIFT_OLD_DIR
old_lib cycles cycles SIFT_OLD_REF=v3.6.0
old_lib include include SIFT_OLD_REF=v3.7.0
old_lib track track SIFT_OLD_REF=v4.1.0
for ref in v3.2.3 v4.0.4 v4.1.4; do old_lib "present-$ref" present "SIFT_OLD_REF=$ref"; done
old_lib scopes scopes SIFT_OLD_REF=v4.3.0 "SIFT_OLD_PATCH=$REPO/scripts/compat/old-lib-patches/v4.x-metapage-tail.patch"
old_lib minors minors51 SIFT_OLD_REF=v5.0.0
old_lib_drain
old_lib meta meta 'SIFT_META_REFS=v3.2.3 v3.6.0 v4.1.4 v4.3.0 v4.3.5 v4.3.6 v4.3.0+patch'
old_lib_drain
done_testing
finish
