#!/usr/bin/env bash
# Keep every subset build context (scripts/run/replication.sh, .dockerignore, test/t/lib/upgrade.bash) in sync with the
# build inputs the Makefile declares (SIFT_BUILD_SCRIPTS / SIFT_BUILD_INPUTS / `make build-inputs`).
#
#   scripts/check/build-context.sh            check this checkout
#   scripts/check/build-context.sh --selftest verify each failure mode on a scratch copy
set -euo pipefail

check_tree() {
	local root=$1 fail=0 line f dir covered
	local inputs=()
	while IFS= read -r line; do
		[[ -z $line ]] || inputs+=("$line")
	done < <(PG_CONFIG=/nonexistent make -s -C "$root" build-inputs)
	if ((${#inputs[@]} == 0)); then
		echo "build-context: 'make -s build-inputs' printed nothing" >&2
		return 1
	fi

	# 1. Every scripts/build/* file invoked or included by Makefile (except optional -include) must be in SIFT_BUILD_SCRIPTS / build-inputs.
	local refs=()
	while IFS= read -r f; do
		[[ -z $f ]] || refs+=("$f")
	done < <(awk '
		/^[[:space:]]*#/ { next }
		/^[[:space:]]*-include[[:space:]]/ { next }
		{
			s = $0
			sub(/#.*/, "", s)
			while (match(s, /scripts\/build\/[A-Za-z0-9._-]+/)) {
				print substr(s, RSTART, RLENGTH)
				s = substr(s, RSTART + RLENGTH)
			}
		}
	' "$root/Makefile" | LC_ALL=C sort -u)

	for f in ${refs[@]+"${refs[@]}"}; do
		covered=0
		for line in "${inputs[@]}"; do
			[[ $line != "$f" ]] || { covered=1; break; }
		done
		if (( ! covered )); then
			echo "build-context: Makefile invokes '$f' which is missing from SIFT_BUILD_SCRIPTS / build-inputs; add it to SIFT_BUILD_SCRIPTS in Makefile (and '!$f' to .dockerignore)" >&2
			fail=1
		fi
	done

	# 2. Every entry of build-inputs must be un-ignored by .dockerignore (exact !entry or parent directory !dir).
	local allows=()
	while IFS= read -r line; do
		[[ $line == !* ]] || continue
		line=${line#!}
		line=${line%/}
		[[ -z $line ]] || allows+=("$line")
	done <"$root/.dockerignore"

	for f in "${inputs[@]}"; do
		covered=0
		for dir in ${allows[@]+"${allows[@]}"}; do
			if [[ $f == "$dir" || $f == "$dir"/* ]]; then
				covered=1
				break
			fi
		done
		if (( ! covered )); then
			echo "build-context: '$f' is in SIFT_BUILD_INPUTS (Makefile) but excluded by .dockerignore; add '!$f' to .dockerignore" >&2
			fail=1
		fi
	done

	# 3. scripts/run/replication.sh must read its build context from `make ... build-inputs`.
	if ! grep -Eq 'make[[:space:]].*build-inputs' "$root/scripts/run/replication.sh"; then
		echo "build-context: scripts/run/replication.sh does not read its build inputs from 'make build-inputs'" >&2
		fail=1
	fi

	return "$fail"
}

selftest() {
	local d out rc
	d=$(mktemp -d "${TMPDIR:-/dev/shm}/sift-build-context.XXXXXX")
	trap 'rm -rf "$d"' RETURN

	make_fixture() {
		local dst=$1
		rm -rf "$dst"
		mkdir -p "$dst/scripts/build" "$dst/scripts/run"
		: >"$dst/scripts/build/harden.mk"
		cat >"$dst/Makefile" <<'EOF'
SIFT_BUILD_SCRIPTS := scripts/build/harden.mk scripts/build/magic.sh
SIFT_BUILD_INPUTS := Makefile pg_sift.control src sql/pg_sift--*.sql $(SIFT_BUILD_SCRIPTS)
.PHONY: build-inputs
build-inputs:
	@printf '%s\n' $(foreach f,$(SIFT_BUILD_INPUTS),'$(f)')
-include scripts/build/testing-regress.mk
include scripts/build/harden.mk
all:
	@./scripts/build/magic.sh $(shlib)
EOF
		cat >"$dst/.dockerignore" <<-'EOF'
			*
			!Makefile
			!pg_sift.control
			!src
			!sql
			!scripts/build/harden.mk
			!scripts/build/magic.sh
		EOF
		cat >"$dst/scripts/run/replication.sh" <<-'EOF'
			#!/usr/bin/env bash
			make -s -C "$REPO" build-inputs
		EOF
	}

	make_fixture "$d/ok"
	check_tree "$d/ok" || { echo "selftest: valid fixture failed" >&2; return 1; }

	# Missing script from SIFT_BUILD_SCRIPTS
	make_fixture "$d/miss-mk"
	printf '\t@./scripts/build/extra.sh\n' >>"$d/miss-mk/Makefile"
	rc=0; out=$(check_tree "$d/miss-mk" 2>&1) || rc=$?
	(( rc != 0 )) && [[ $out == *'scripts/build/extra.sh'* && $out == *'SIFT_BUILD_SCRIPTS'* ]] || {
		echo "selftest: missing Makefile script was not caught (rc=$rc, out=$out)" >&2; return 1
	}

	# Missing entry from .dockerignore
	make_fixture "$d/miss-docker"
	grep -v '^!scripts/build/magic.sh$' "$d/miss-docker/.dockerignore" >"$d/miss-docker/.dockerignore.new"
	mv "$d/miss-docker/.dockerignore.new" "$d/miss-docker/.dockerignore"
	rc=0; out=$(check_tree "$d/miss-docker" 2>&1) || rc=$?
	(( rc != 0 )) && [[ $out == *'scripts/build/magic.sh'* && $out == *'.dockerignore'* ]] || {
		echo "selftest: missing .dockerignore entry was not caught (rc=$rc, out=$out)" >&2; return 1
	}

	# replication.sh not using build-inputs
	make_fixture "$d/miss-repl"
	printf '#!/usr/bin/env bash\ngit ls-files Makefile\n' >"$d/miss-repl/scripts/run/replication.sh"
	rc=0; out=$(check_tree "$d/miss-repl" 2>&1) || rc=$?
	(( rc != 0 )) && [[ $out == *'replication.sh'* ]] || {
		echo "selftest: hardcoded replication.sh was not caught (rc=$rc, out=$out)" >&2; return 1
	}

	echo "build-context: selftest ok"
}

case ${1:-} in
	--selftest) selftest ;;
	'')
		REPO=$(cd "$(dirname "$0")/../.." && pwd)
		check_tree "$REPO"
		echo "build-context: ok"
		;;
	*) echo "usage: $0 [--selftest]" >&2; exit 2 ;;
esac
