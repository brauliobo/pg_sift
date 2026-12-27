#!/usr/bin/env bash
# The CI images (scripts/ci/Dockerfile): one for each PostgreSQL major, tagged by the content of what builds it, so a tree runs on the image of its own recipe or,
# when that image is not published (a pull request that changes the recipe, a fork, the first run before .github/workflows/ci-images.yml), installs with apt on the runner.
#   scripts/ci/image.sh ref PG           ghcr.io/<owner>/<repo>-ci:pg<PG>-<hash of the recipe> (GITHUB_REPOSITORY)
#   scripts/ci/image.sh probe PG...      {"<PG>": "<ref>"} for a published image, "" for one that is not (the package is public: no login)
#   scripts/ci/image.sh build PG TAG     builds the image of PG as TAG
#   scripts/ci/image.sh smoke TAG        the tools the shards call, run in TAG as the user and with the options of ci-pg-test.yml
set -euo pipefail
cd "$(dirname "$0")/../.."

RECIPE=(scripts/ci/Dockerfile scripts/build/pgdg-repo.sh scripts/build/apt-install.sh)
OPTIONS=(--user 1001:1001 --tmpfs '/dev/shm:rw,nosuid,nodev,exec,size=7g')

ref() { echo "ghcr.io/${GITHUB_REPOSITORY,,}-ci:pg$1-$(cat ${RECIPE[@]+"${RECIPE[@]}"} | scripts/build/sha256.sh | cut -c1-12)"; }

probe() {
	local pg r
	for pg; do
		r=$(ref "$pg")
		docker manifest inspect "$r" >/dev/null 2>&1 || r=
		jq -n --arg pg "$pg" --arg r "$r" '{($pg): $r}'
	done | jq -sc add
}

smoke() {
	docker run --rm ${OPTIONS[@]+"${OPTIONS[@]}"} -w /tmp "$1" bash -euo pipefail -c '
		pgxs=$(dirname "$(dirname "$(pg_config --pgxs)")")
		for t in pg_config postgres initdb pg_ctl psql pgbench ccache ld.lld zstd lz4 gcc cargo rustc make git python3 jq bc gdb sudo column clang; do command -v "$t" >/dev/null || { echo "missing $t"; exit 1; }; done
		for t in test/regress/pg_regress test/isolation/pg_isolation_regress test/isolation/isolationtester; do [[ -x $pgxs/$t ]] || { echo "missing $pgxs/$t"; exit 1; }; done
		echo "int LLVMFuzzerTestOneInput(const unsigned char *d, unsigned long n) { return 0; }" | clang -fsanitize=fuzzer -x c - -o /tmp/fz_probe && rm -f /tmp/fz_probe
		PERL5LIB=$pgxs/test/perl perl -MIPC::Run -MPostgreSQL::Test::Cluster -e 1
		(( $(df -Pm /dev/shm | awk "NR == 2 { print \$4 }") >= 6000 )) || { echo "/dev/shm under 6000 MB"; exit 1; }
		cp /bin/true /dev/shm/exec-probe && /dev/shm/exec-probe || { echo "/dev/shm is noexec: the library the shards install there does not load"; exit 1; }
		[[ $(id -u) == 1001 ]] && sudo -n true
		d=/tmp/smoke && initdb -D "$d" -A trust -U postgres --no-locale >/dev/null && pg_ctl -D "$d" -o "-k $d -c listen_addresses=" -w start >/dev/null
		psql -h "$d" -U postgres -Atc "SELECT version()" && pg_ctl -D "$d" -m fast stop >/dev/null
		echo "smoke: $(pg_config --version), runner $(id -u), /dev/shm $(df -Pm /dev/shm | awk "NR == 2 { print \$4 }") MB"'
}

case ${1:-} in
ref) ref "$2" ;;
probe) shift; probe "$@" ;;
build) docker build -f scripts/ci/Dockerfile --build-arg "PG_MAJOR=$2" -t "$3" scripts/build ;;
smoke) smoke "$2" ;;
*) sed -n '2,7p' "$0" >&2; exit 2 ;;
esac
