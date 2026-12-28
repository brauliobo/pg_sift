#!/usr/bin/env bash
# The cargo build of libsift_rs.a (scripts/build/rust.mk), shared across worktrees: rust.sh ROOT LIB cargo ARGS...
#   An entry is keyed by the content of ROOT/rust and the shared PostgreSQL layout, the toolchain, the flags and the cargo arguments, none of them naming ROOT: a tree
#   any worktree already built is copied, not compiled. SIFT_RUST_CACHE=0 always runs cargo. SIFT_RUST_CACHE_DIR (~/.cache/sift-rust) holds at most
#   SIFT_RUST_CACHE_MB (8192) MiB, the least recently used entries go first. SIFT_RUST_TOOLCHAIN=ID names the toolchain in the key instead of the versions of
#   rustc and cargo: CI links one archive (a C ABI static library) into jobs whose own toolchain differs from the one that built it.
#   In a git checkout with SIFT_OUT, the build directory records its owner and the stale build output beside it is pruned (scripts/build/tmpfs-reap.py --stale).
#   rust.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

key() {
	{
		if [[ -n ${SIFT_RUST_TOOLCHAIN:-} ]]; then echo "$SIFT_RUST_TOOLCHAIN"; else (cd "$root/rust" && "${RUSTC:-rustc}" -vV && "$1" -V); fi
		printf '%s\n' "$@"
		env | grep -E '^(RUSTFLAGS|CARGO_ENCODED_RUSTFLAGS|CARGO_INCREMENTAL|CARGO_PROFILE_|CARGO_BUILD_(RUSTFLAGS|TARGET)|RUSTC)' | LC_ALL=C sort || :
		[[ -f "$root/postgres/pg_sys_layout.inc" ]] && "$here/sha256.sh" "$root/postgres/pg_sys_layout.inc"
		(cd "$root/rust" && find . -path ./target -prune -o -type f -print0 | LC_ALL=C sort -z | xargs -0 "$here/sha256.sh")
	} | sed "s|$root|.|g" | "$here/sha256.sh" | cut -c1-32
}

trim() {
	local kb total=0 entry
	find "$cache" -name '*.tmp' -mmin +60 -delete
	while IFS= read -r entry; do
		kb=$(( $(wc -c <"$entry") / 1024 + 1 ))
		(( (total += kb) <= ${SIFT_RUST_CACHE_MB:-8192} * 1024 )) || rm -f "$entry"
	done < <(ls -t "$cache"/*.a 2>/dev/null)
}

# at most once an hour for each directory of builds
prune_siblings() {
	[[ -n ${SIFT_OUT:-} && -e $root/.git && ! -e $SIFT_OUT/.git ]] || return 0
	local parent; parent=$(dirname "$SIFT_OUT")
	[[ -w $parent ]] || return 0
	mkdir -p "$SIFT_OUT" && printf %s "$root" >"$SIFT_OUT/.sift-checkout"
	[[ -z $(find "$parent/.sift-pruned" -mmin -60 2>/dev/null) ]] || return 0
	touch "$parent/.sift-pruned"
	python3 -I "$here/tmpfs-reap.py" --stale "$parent"
}

build() {
	root=$(cd "$1" && pwd) lib=$2; shift 2
	prune_siblings
	# a package build sandbox has no writable home: it builds with cargo alone
	[[ ${SIFT_RUST_CACHE:-1} != 0 && -w ${HOME:-} ]] || exec "$@"
	cache=${SIFT_RUST_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/sift-rust}
	mkdir -p "$cache" "$(dirname "$lib")"
	local key entry stamp
	key=$(key "$@") entry=$cache/$key.a
	if [[ -f $entry ]]; then
		echo "rust-build: $lib from $entry"
		# renamed into place: cargo's own artifact is a hard link of LIB and must not be written through
		cp "$entry" "$lib.tmp" && mv "$lib.tmp" "$lib"
		touch "$entry"
		return
	fi
	stamp=$cache/$$.tmp
	"$@"
	# stored whenever cargo leaves the archive in place (including hardlinked reuse with an older mtime) and no source changed meanwhile
	if [[ -f $lib && $(key "$@") == "$key" ]]; then
		cp "$lib" "$stamp" && mv "$stamp" "$entry"
		trim
	fi
	rm -f "$stamp"
}

selftest() {
	local t; t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	export SIFT_RUST_CACHE_DIR=$t/cache
	unset SIFT_OUT SIFT_RUST_CACHE SIFT_RUST_TOOLCHAIN
	printf '#!/bin/sh\n[ "$1" = -V ] && exec echo fake 1\necho run >>"%s/runs"\ncat "$2/rust/a.rs" >"$2/lib.a"\n' "$t" >"$t/cargo"
	chmod +x "$t/cargo"
	local wt
	for wt in one two; do
		mkdir -p "$t/$wt/rust" "$t/$wt/postgres"
		echo v1 >"$t/$wt/rust/a.rs"
		echo layout >"$t/$wt/postgres/pg_sys_layout.inc"
		"$0" "$t/$wt" "$t/$wt/lib.a" "$t/cargo" build "$t/$wt" >/dev/null
	done
	[[ $(wc -l <"$t/runs") -eq 1 && $(<"$t/two/lib.a") == v1 ]] || { echo "rust-build: an equal tree of another path was not served from the cache" >&2; return 1; }
	export SIFT_RUST_TOOLCHAIN=pinned
	"$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	cp "$t/cargo" "$t/cargo.first" && printf '#!/bin/sh\nexit 1\n' >"$t/cargo"
	"$0" "$t/two" "$t/two/lib.a" "$t/cargo" build "$t/two" >/dev/null || { echo "rust-build: a pinned toolchain did not share the entry" >&2; return 1; }
	mv "$t/cargo.first" "$t/cargo" && unset SIFT_RUST_TOOLCHAIN
	echo v2 >"$t/two/rust/a.rs"
	"$0" "$t/two" "$t/two/lib.a" "$t/cargo" build "$t/two" >/dev/null
	[[ $(wc -l <"$t/runs") -eq 3 && $(<"$t/two/lib.a") == v2 ]] || { echo "rust-build: a changed source was served from the cache" >&2; return 1; }
	echo changed >"$t/one/postgres/pg_sys_layout.inc"
	SIFT_RUST_CACHE_MB=0 "$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	[[ $(wc -l <"$t/runs") -eq 4 ]] || { echo "rust-build: a changed layout was served from the cache" >&2; return 1; }
	[[ -z $(find "$t/cache" -name '*.a') ]] || { echo "rust-build: the cache was not trimmed to its size" >&2; return 1; }
	# an archive cargo hardlinked from target/ keeps its earlier mtime; it still populates an empty cache
	printf '#!/bin/sh\n[ "$1" = -V ] && exec echo fake 1\ncat "$2/rust/a.rs" >"$2/lib.a"\ntouch -t 202001010000 "$2/lib.a"\n' >"$t/cargo"
	chmod +x "$t/cargo"
	"$0" "$t/one" "$t/one/lib.a" "$t/cargo" build "$t/one" >/dev/null
	[[ -n $(find "$t/cache" -name '*.a') ]] || { echo "rust-build: an older-mtime archive was not cached" >&2; return 1; }
	echo "rust-build selftest: ok"
}

case ${1:-} in
	--selftest) selftest ;;
	*) build "$@" ;;
esac
