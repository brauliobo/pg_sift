#!/usr/bin/env bash
# Build and smoke-test the PostgreSQL (PGDG) .deb and .rpm of a pg_sift git ref, one pair for each major of PGS and each architecture of ARCHES, and the Amazon Linux 2023 .rpm, in throwaway docker containers.
# The source is `git archive REF`; the packaging recipes (packaging/) come from this checkout. The package version is the tag
# (v1.1.0 -> 1.1.0); a ref that is not a tag gets default_version.0~git<sha>.
#
#   scripts/package/run.sh [all] [REF [OUTDIR]]   build deb and rpm of every major (FAMILIES="deb", "rpm" or "amzn", PGS="18" or "17 19" for fewer) for the
#                                              architecture of this host, test each on every image below, check that none is missing, write OUTDIR/SHA256SUMS
#   PG=18 scripts/package/run.sh build IMAGE REF OUTDIR  build the package of IMAGE's family (debian/ubuntu: deb; rocky/alma: rpm) for that major
#   scripts/package/run.sh test IMAGE PACKAGE      install PACKAGE in a fresh IMAGE container, run packaging/smoke.sql, remove it
#   scripts/package/run.sh verify DIR              every package of PGS, FAMILIES and ARCHES is in DIR (the release publishes only a complete set)
#   scripts/package/run.sh matrix                  the packages of PGS, FAMILIES and ARCHES as the JSON matrix of the release workflow
#   scripts/package/run.sh --selftest              verify on a scratch directory; no literal major in the recipes of packaging/
#
# REF defaults to HEAD, OUTDIR to dist/. PGS is the list of PostgreSQL majors the release carries (17, 18 and 19, all from PGDG). ARCHES is the list of architectures (x86_64 and aarch64, as uname -m names them): a host builds its own, the
# images are the native ones, so aarch64 is built on an arm64 host (the release runs it on a hosted arm runner). Override the images with BUILD_DEB, BUILD_RPM, TEST_DEB, TEST_RPM (space-separated lists).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
PGS=${PGS:-17 18 19}
# amzn: the .rpm for Amazon Linux 2023, whose PostgreSQL comes from the distribution (/usr/lib64/pgsql, one major at a time, no 19), not from PGDG
FAMILIES=${FAMILIES:-deb rpm amzn}
AMZN_PGS=${AMZN_PGS:-17 18}
ARCHES=${ARCHES:-x86_64 aarch64}
HOST_ARCH=$(uname -m); HOST_ARCH=${HOST_ARCH/arm64/aarch64}
# the oldest glibc of the test images (2.35 on Ubuntu 22.04): a library is only as portable as the machine that links it (dpkg-shlibdeps)
BUILD_DEB=${BUILD_DEB:-ubuntu:22.04}
BUILD_RPM=${BUILD_RPM:-rockylinux/rockylinux:9}
TEST_DEB=${TEST_DEB:-debian:12 debian:trixie ubuntu:22.04 ubuntu:24.04}
TEST_RPM=${TEST_RPM:-rockylinux/rockylinux:9 almalinux:9 almalinux:10}
BUILD_AMZN=${BUILD_AMZN:-amazonlinux:2023}
TEST_AMZN=${TEST_AMZN:-amazonlinux:2023}

run() { # run IMAGE OUTDIR MODE [docker args...]: packaging/container.sh MODE in a throwaway container
	local image=$1 out=$2 mode=$3; shift 3
	docker run --rm --cpus "$("$REPO/scripts/build/docker-cpus.sh")" -e HOST_UID="$(id -u)" -v "$REPO/packaging:/pkg:ro" -v "$REPO/packaging/net.sh:/net.sh:ro" -v "$REPO/scripts/check/aarch64-baseline.sh:/aarch64-baseline.sh:ro" -v "$REPO/scripts/build/isa.sh:/isa.sh:ro" -v "$REPO/scripts/build/isa-scan.sh:/isa-scan.sh:ro" -v "$out:/out" "$@" "$image" /pkg/container.sh "$mode"
}

build() {
	local image=$1 ref=$2 out; mkdir -p "$3" && out=$(cd "$3" && pwd)
	local ver epoch src; epoch=$(git -C "$REPO" log -1 --format=%ct "$ref")
	ver=$(git -C "$REPO" describe --tags --exact-match "$ref" 2>/dev/null | sed 's/^v//') || true
	[[ -n $ver ]] || ver=$(git -C "$REPO" show "$ref:pg_sift.control" | sed -n "s/^default_version *= *'\(.*\)'/\1/p").0~git$(git -C "$REPO" rev-parse --short "$ref")
	src=$(mktemp -d -p "$TMP")
	git -C "$REPO" archive --format=tar.gz --prefix="pg_sift-$ver/" -o "$src/pg_sift-$ver.tar.gz" "$ref"
	run "$image" "$out" build -e PG="${PG:?}" -e VER="$ver" -e EPOCH="$epoch" -v "$src:/src:ro"
}

pkg_glob() { # FAMILY MAJOR ARCH: the file name pattern of that package
	case $1 in
		deb) local deb=$3; deb=${deb/x86_64/amd64}; echo "postgresql-$2-pg-sift_*_${deb/aarch64/arm64}.deb" ;;
		rpm) echo "pg_sift_$2-*.el9.$3.rpm" ;;
		amzn) echo "pg_sift_$2-*.amzn2023.$3.rpm" ;;
	esac
}

ext() { if [[ $1 == deb ]]; then echo deb; else echo rpm; fi; }

# combos: "FAMILY MAJOR" for each package of one architecture
combos() {
	local pg fam
	for pg in $PGS; do for fam in $FAMILIES; do
		if [[ $fam != amzn || " $AMZN_PGS " == *" $pg "* ]]; then echo "$fam $pg"; fi
	done; done
}

matrix() {
	local arch fam pg sep=
	printf '{"include":['
	for arch in $ARCHES; do while read -r fam pg; do
		printf '%s{"pg":%s,"family":"%s","arch":"%s","ext":"%s"}' "$sep" "$pg" "$fam" "$arch" "$(ext "$fam")"; sep=,
	done < <(combos); done
	printf ']}'
}

test_package() {
	local image=$1 pkg; pkg=$(realpath "$2")
	run "$image" "$(dirname "$pkg")" test -e PKG="$(basename "$pkg")"
}

# test_all PACKAGE IMAGE...: the images in parallel (each waits on its own mirrors), their output in the order of the list
test_all() {
	local pkg=$1 image n=0 pids=() rc=0; shift
	for image in "$@"; do test_package "$image" "$pkg" >"$TMP/test.$n" 2>&1 & pids+=($!); n=$((n + 1)); done
	for n in "${!pids[@]}"; do wait "${pids[n]}" || rc=1; cat "$TMP/test.$n"; done
	return $rc
}

verify() {
	local dir=$1 fam pg arch missing=()
	for arch in $ARCHES; do while read -r fam pg; do
		compgen -G "$dir/$(pkg_glob "$fam" "$pg" "$arch")" >/dev/null || missing+=("$(pkg_glob "$fam" "$pg" "$arch")")
	done < <(combos); done
	(( ${#missing[@]} == 0 )) || { echo "package.sh: missing in $dir: ${missing[*]-}" >&2; return 1; }
}

all() {
	local ref=${1:-HEAD} out=${2:-$REPO/dist} fam pg b t files
	for fam in $FAMILIES; do rm -f "$out"/*."$(ext "$fam")"; done
	while read -r fam pg; do
		b=BUILD_${fam^^} t=TEST_${fam^^}
		PG=$pg build "${!b}" "$ref" "$out"
		files=("$out"/$(pkg_glob "$fam" "$pg" "$HOST_ARCH"))
		test_all "${files[0]}" ${!t}
	done < <(combos)
	ARCHES=$HOST_ARCH verify "$out"
	(cd "$out" && shopt -s nullglob && "$REPO/scripts/build/sha256.sh" *.deb *.rpm > SHA256SUMS && cat SHA256SUMS)
}

selftest() {
	local d f pg fam arch n bad=0
	d=$(mktemp -d -p "$TMP")
	for arch in $ARCHES; do while read -r fam pg; do : > "$d/$(pkg_glob "$fam" "$pg" "$arch" | sed 's/\*/3.0.0/')"; done < <(combos); done
	verify "$d" || { echo "FAIL: verify rejects a complete set"; bad=1; }
	f=$(ls "$d" | sed -n '1p'); rm "$d/$f"
	verify "$d" 2>/dev/null && { echo "FAIL: verify accepts a set without $f"; bad=1; }
	# the major is a placeholder (@PG@, %{pgmajor}) in the recipes, never a literal one
	! grep -nE 'postgresql-[0-9]|pgsql-[0-9]|pg_sift_[0-9]' "$REPO"/packaging/debian/* "$REPO"/packaging/pg_sift.spec || { echo "FAIL: a literal PostgreSQL major in packaging/"; bad=1; }
	# the smoke test of a package scans its library for instructions above the baseline (armv8-a; x86-64 outside the multi-versioned clones) (a -march in a distribution's flags would fail the release)
	grep -q '/aarch64-baseline.sh' "$REPO/packaging/container.sh" && grep -q 'aarch64-baseline.sh:/aarch64-baseline.sh' "$REPO/scripts/package/run.sh" && grep -q '/isa.sh --so' "$REPO/packaging/container.sh" && grep -q 'isa-scan.sh:/isa-scan.sh' "$REPO/scripts/package/run.sh" || { echo "FAIL: the smoke test does not run scripts/check/aarch64-baseline.sh and scripts/build/isa.sh"; bad=1; }
	grep -q @PG@ "$REPO/packaging/debian/control" || { echo "FAIL: packaging/debian/control has no @PG@"; bad=1; }
	# no architecture in the recipes either: dpkg and rpmbuild name the package after the host
	! grep -nE 'Architecture: (amd64|arm64)|ExclusiveArch: *x86_64 *$' "$REPO/packaging/debian/control" "$REPO/packaging/pg_sift.spec" || { echo "FAIL: a single architecture in packaging/"; bad=1; }
	# the file name of each architecture is told apart: a set of one architecture is not a set of both
	rm "$d"/*aarch64* "$d"/*arm64* 2>/dev/null; touch "$d/$(pkg_glob deb "${PGS%% *}" x86_64 | sed 's/\*/3.0.0/')"
	verify "$d" 2>/dev/null && { echo "FAIL: verify accepts a set without the packages of aarch64"; bad=1; }
	# the matrix lists exactly the packages verify requires, one job each
	n=$(( $(matrix | grep -o '"pg"' | wc -l) ))
	[[ $n == $(( $(combos | wc -l) * $(wc -w <<<"$ARCHES") )) ]] || { echo "FAIL: the matrix has $n jobs, not the packages of PGS, FAMILIES and ARCHES"; bad=1; }
	for pg in $PGS; do
		[[ " $AMZN_PGS " == *" $pg "* ]] || ! matrix | grep "\"pg\":$pg,\"family\":\"amzn\"" >/dev/null || { echo "FAIL: the matrix has an amzn job for $pg, a major the distribution lacks"; bad=1; }
	done
	(( bad == 0 )) && echo "package selftest: verify names every missing package of PGS ($PGS), FAMILIES ($FAMILIES; amzn for $AMZN_PGS) and ARCHES ($ARCHES), the matrix has a job for each; the recipes carry no literal major or architecture"
	return $bad
}

case ${1:-all} in
	build)        shift; build "$@" ;;
	test)         shift; test_package "$@" ;;
	all)          shift || true; all "$@" ;;
	verify)       shift; verify "$@" ;;
	matrix)       matrix ;;
	--selftest)   selftest ;;
	*)            all "$@" ;;
esac
