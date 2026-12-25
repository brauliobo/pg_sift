#!/usr/bin/env bash
# Replication test (test/t/core/replication.sh): a physical hot standby and a logical subscriber against the same primary, with
# the results compared after every kind of write. Exit 1 on a failed check; the nodes and temporary files are removed.
#
#   scripts/run/replication.sh              nodes are clusters in a temp dir (pgtest.sh staging, unix sockets, free port range)
#   scripts/run/replication.sh --container  nodes are docker containers with separate filesystems: PostgreSQL ($PG_IMAGE, default
#                                       postgres:18, major 17 or 18) with pg_sift built from this tree, one docker network
#
# PROVE_FLAGS (default -v) goes to prove.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
export PROVE_FLAGS=${PROVE_FLAGS--v}
TMP=$(mktemp -d /tmp/sift-replication.XXXXXX)
NET=pg_sift-repl-$$
cleanup() {
	local rc=$?
	docker ps -aq --filter "name=^$NET-" 2>/dev/null | xargs -r docker rm -f >/dev/null
	docker network rm "$NET" >/dev/null 2>&1 || true
	docker image rm "$NET" "$NET-build" >/dev/null 2>&1 || true
	if (( rc )); then echo "replication: failed, logs in $TMP/tap" >&2; else rm -rf "$TMP"; fi
}
trap cleanup EXIT

local_nodes() {
	export SIFT_TMP=$TMP SIFT_PORT=${SIFT_PORT:-$((56100 + RANDOM % 60))}
	"$REPO/scripts/pgtest.sh" install >/dev/null
	"$REPO/scripts/pgtest.sh" tap core/replication
}

# the image: PG_IMAGE plus the pg_sift sources of the working tree (tracked files), built and installed with make
container_nodes() {
	local ctx=$TMP/image cache=${CCACHE_DIR:-$TMP/ccache} line inputs=()
	mkdir -p "$cache"
	mkdir "$ctx"
	while IFS= read -r line; do
		[[ -z $line ]] || inputs+=("$line")
	done < <(make -s -C "$REPO" build-inputs)
	(cd "$REPO" && git ls-files -z -- ${inputs[@]+"${inputs[@]}"} | tar --null -T - -cf -) | tar -xf - -C "$ctx"
	cat >"$ctx/Dockerfile" <<-EOF
		FROM ${PG_IMAGE:-postgres:18}
		RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends build-essential liblz4-dev libzstd-dev libicu-dev postgresql-server-dev-\$PG_MAJOR ccache lld && \\
			if apt-cache show rustc-web cargo-web >/dev/null 2>&1; then \\
				apt-get install -y -qq --no-install-recommends rustc-web cargo-web; \\
			else \\
				apt-get install -y -qq --no-install-recommends rustc cargo; \\
			fi
	EOF
	nice docker build -q -t "$NET-build" - <"$ctx/Dockerfile" >/dev/null
	docker run --name "$NET-builder" -v "$ctx:/src:ro" -v "$cache:/ccache" \
		-e CCACHE_DIR=/ccache -e CCACHE_BASEDIR=/build -e CCACHE_NOHASHDIR=1 \
		-e CCACHE_COMPRESS=1 -e "CCACHE_COMPRESSLEVEL=${CCACHE_COMPRESSLEVEL:-6}" \
		-e "CCACHE_COMPILERCHECK=${CCACHE_COMPILERCHECK:-content}" \
		-e CCACHE_SLOPPINESS=time_macros,include_file_mtime -e "CACHE_OWNER=$(id -u):$(id -g)" \
		-e "CCACHE_MAXSIZE=${CCACHE_MAXSIZE:-500M}" \
		-e SIFT_BUILD_ID="$("$REPO/scripts/build/id.sh" "$REPO")" -e SIFT_FAST_DEBUG=1 -e PGPORT="${SIFT_PORT:-5432}" \
		"$NET-build" bash -ec '
			trap '\''chown -R "$CACHE_OWNER" "$CCACHE_DIR"'\'' EXIT
			cp -r /src /build
			nice make -C /build -j4 USE_PGXS=1 install
			echo "port = $PGPORT" >>"$(pg_config --sharedir)/postgresql.conf.sample"
			ccache -c >/dev/null || true
			ccache -s
			rm -rf /build
		'
	docker commit --change 'CMD ["postgres"]' "$NET-builder" "$NET" >/dev/null
	docker rm "$NET-builder" >/dev/null
	docker network create "$NET" >/dev/null
	cd "$REPO/test"
	SIFT_REPO=$REPO SIFT_NODES=docker SIFT_IMAGE=$NET SIFT_DOCKER_NET=$NET SIFT_TMP=$TMP prove ${PROVE_FLAGS} --exec bash t/core/replication.sh
}

case ${1:-} in
	'') local_nodes ;;
	--container) container_nodes ;;
	*) sed -n '2,11p' "$0"; exit 1 ;;
esac
