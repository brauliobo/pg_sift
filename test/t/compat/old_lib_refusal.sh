#!/usr/bin/env bash
# The refusal path of the table write path and the upgrade path from 3.0.1: a sift_table that has had rows with their own versions (unfrozen groups, column format 1.4,
# on-disk format 1.3) is refused with a format error, and returns no row, by a server that loads the older library (3.0.1, built from
# the repository by scripts/compat/old-lib.sh and kept in the build cache of old-lib-check.sh). Skipped when that library cannot be built here:
# no v3.0.1 in the repository, or PostgreSQL 17 (no extension_control_path to hold two builds).
# SIFT_OLD_LIB_SLICE=K/N (scripts/ci/plan.sh) runs the checks of the Kth of N runs of RELEASES only: a release takes three to four minutes of a CI lane to build, and the cache of the built
# releases does not outlive the ccache generations the next run saves, so one job that built all of them outlasted CI_JOB_TIMEOUT.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

REPO=${SIFT_REPO:?}
RELEASES=(v3.0.1 v3.2.3 v3.6.0 v3.7.0 v4.0.4 v4.1.0 v4.1.4 v4.3.0 v4.3.0+patch v4.3.5 v4.3.6 v5.0.0)
PATCH=$REPO/scripts/compat/old-lib-patches/v4.x-metapage-tail.patch
IFS=/ read -r slice slices <<<"${SIFT_OLD_LIB_SLICE:-1/1}"
lo=$(((slice - 1) * ${#RELEASES[@]} / slices)) hi=$((slice * ${#RELEASES[@]} / slices))
mine=("${RELEASES[@]:lo:hi-lo}")
((${#mine[@]} > 0)) || bail "slice $slice/$slices holds no release"
# release_env RELEASE: REL_ENV, the settings of scripts/compat/old-lib.sh that build RELEASE (v4.3.0+patch: 4.3.0 with the patch that 4.3.6 carries)
release_env() { REL_ENV=("SIFT_OLD_REF=${1%+patch}"); [[ $1 != *+patch ]] || REL_ENV+=("SIFT_OLD_PATCH=$PATCH"); }
if [[ -n ${SIFT_OLD_DIR:-} ]]; then export SIFT_OLD_CACHE=${SIFT_OLD_CACHE:-$SIFT_OLD_DIR/refs}; fi
unset SIFT_OLD_DIR
parent="$TAPDIR/old-lib-parent"
rm -rf "$parent"
mkdir -p "$parent$(pg_config --pkglibdir)" "$parent$(pg_config --sharedir)/extension"
files=("$parent/.flavor" "$parent$(pg_config --pkglibdir)/pg_sift$DLSUFFIX" "$parent$(pg_config --sharedir)/extension/pg_sift.control")
for file in "${files[@]}"; do echo current-testing-install >"$file"; done
before=$("$REPO/scripts/build/sha256.sh" "${files[@]}")
release_env "${mine[0]}"
root=$(env SIFT_ROOT="$parent" "${REL_ENV[@]}" "$REPO/scripts/compat/old-lib.sh" build)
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
labels=() pids=() started=0
# old_lib LABEL RELEASE MODE [VAR=VALUE...]: the check MODE of scripts/compat/old-lib.sh against RELEASE, on a worker of its own, when RELEASE is one of this slice
old_lib() {
	local label=$1 release=$2 mode=$3
	shift 3
	[[ " ${RELEASES[*]} " == *" $release "* ]] || bail "$label: $release is not in RELEASES"
	[[ " ${mine[*]} " == *" $release "* ]] || return 0
	release_env "$release"
	# Each postmaster listens only in its own Unix socket directory, named by the order of the check: a label would lengthen the socket path past the 107 bytes PostgreSQL takes.
	local tmp=$TAPDIR/ol$((started++))
	env "SIFT_TMP=$tmp" "SIFT_MAKE_JOBS=$((jobs / workers))" "${REL_ENV[@]}" \
		"$@" "$REPO/scripts/compat/old-lib.sh" "$mode" >"$TAPDIR/old-lib-$label.out" 2>&1 &
	labels+=("$label")
	pids+=("$!")
	((${#pids[@]} < workers)) || old_lib_wait
}
# the oldest check still running: its report, and its worker for the next one (a wave that waited for its slowest check left the other workers idle)
old_lib_wait() {
	local rc=0
	wait "${pids[0]}" || rc=$?
	old_lib_report "${labels[0]}" "$rc" || [[ ${labels[0]} != run ]] || bail "the cached library became unavailable"
	labels=("${labels[@]:1}") pids=("${pids[@]:1}")
}
old_lib_drain() { while ((${#pids[@]} > 0)); do old_lib_wait; done; }

old_lib run v3.0.1 run
old_lib upgrade v3.0.1 upgrade
old_lib cycles v3.6.0 cycles
old_lib include v3.7.0 include
old_lib track v4.1.0 track
for ref in v3.2.3 v4.0.4 v4.1.4; do old_lib "present-$ref" "$ref" present; done
old_lib scopes v4.3.0+patch scopes
old_lib minors v5.0.0 minors51
for ref in v3.2.3 v3.6.0 v4.1.4 v4.3.0 v4.3.5 v4.3.6 v4.3.0+patch; do old_lib "meta-$ref" "$ref" meta "SIFT_META_REFS=$ref"; done
old_lib_drain
done_testing
finish
