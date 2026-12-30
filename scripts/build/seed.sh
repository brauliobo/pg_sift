#!/usr/bin/env bash
# Seeds rust/target of a new git worktree from the sibling worktree with the closest rust/ sources: the copy shares its blocks (reflink) and cargo then compiles
# only what differs. It does nothing outside a linked worktree, for a profile already built here, or without a sibling on a filesystem with reflinks.
#   seed.sh [CHECKOUT]   from CHECKOUT, or the closest sibling; run once by scripts/build/rust.sh before the first cargo build, or by hand (or a post-checkout hook) after `git worktree add`
#   seed.sh --selftest
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
profiles='debug sift-opt' stamp=.rs-flags-sift-opt

# usable CHECKOUT PROFILE: it has built the profile, with flags that do not name the checkout itself: cargo would reuse none of its crates
usable() {
	[[ -d $1/rust/target/$2/build ]] && { [[ $2 != sift-opt ]] || ! grep -qsF "$1" "$1/rust/target/$stamp"; }
}

# the siblings with a target, those with both profiles, the flags of make (.rs-flags-*) of this one, and the fewest changed sources first: at most the 12 built last are compared
donors() {
	local wt profile missing built=()
	while IFS= read -r wt; do
		[[ $wt == "$root" ]] || for profile in $profiles; do [[ ! -d $wt/rust/target/$profile/build ]] || built+=("$wt/rust/target/$profile/build"); done
	done < <(git -C "$root" worktree list --porcelain | sed -n 's/^worktree //p')
	[[ -n ${built[*]-} ]] || return 0
	ls -dt ${built[@]+"${built[@]}"} | sed 's|/rust/target/[^/]*/build$||' | awk '!seen[$0]++' | head -n 12 | while IFS= read -r wt; do
		missing=0
		for profile in $profiles; do usable "$wt" "$profile" || missing=$((missing + 1)); done
		[[ ! -e $root/rust/target/$stamp ]] || cmp -s "$root/rust/target/$stamp" "$wt/rust/target/$stamp" || missing=$((missing + 1))
		echo "$missing $(git -C "$root" diff-tree -r --name-only "$(git -C "$wt" rev-parse HEAD)" HEAD -- rust | wc -l) $wt"
	done | sort -n -k1,1 -k2,2 -s | cut -d' ' -f3-
}

# cargo holds .cargo-build-lock while it writes; the incremental state names the donor's path, so rustc would ignore it
copy_profile() {
	local from=$1 to=$2 item
	mkdir -p "$to"
	for item in "$from"/* "$from"/.fingerprint; do
		[[ ! -e $item || $item == */incremental || $item == *.a || $item == *.d ]] || cp -a --reflink="${SIFT_SEED_REFLINK:-always}" "$item" "$to/" 2>/dev/null || return 1
	done
}

seed_from() {
	local donor=$1 profile lock seeded=
	for profile in $missing_profiles; do
		usable "$donor" "$profile" || continue
		lock=$donor/rust/target/$profile/.cargo-build-lock
		[[ ! -e $lock ]] || { exec 7<"$lock"; flock -s -n 7 || return 1; }
		copy_profile "$donor/rust/target/$profile" "$new/$profile" || return 1
		seeded=1
	done
	[[ -n $seeded ]]
}

seed() {
	local donor profile missing_profiles=
	new=$root/rust/target.seed.$$
	[[ -f $root/.git ]] && command -v flock >/dev/null && command -v python3 >/dev/null || return 0
	for profile in $profiles; do [[ -e $root/rust/target/$profile/build ]] || missing_profiles+=" $profile"; done
	[[ -n $missing_profiles ]] || return 0
	trap 'rm -rf "$new"' EXIT
	while IFS= read -r donor; do
		rm -rf "$new"
		seed_from "$donor" || continue
		exec 7>&-
		python3 -I "$here/cargo-mtimes.py" --adopt "$donor"
		for profile in "$new"/*; do
			mkdir -p "$root/rust/target/${profile##*/}"
			(shopt -s dotglob && mv "$profile"/* "$root/rust/target/${profile##*/}/")
		done
		echo "seed: rust/target from $donor"
		return
	done < <([[ -n ${1:-} ]] && echo "$1" || donors)
}

# a donor built after the new worktree was checked out, then every kind of change on top of the seed
selftest() {
	local t main new; t=$(mktemp -d); trap "rm -rf '$t'" EXIT
	main=$t/main new=$t/new
	export SIFT_SEED_REFLINK=auto CARGO_NET_OFFLINE=true GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
	unset CARGO_TARGET_DIR RUSTFLAGS RUSTC_WRAPPER CARGO_INCREMENTAL CI
	mkdir -p "$main/scripts/build" "$main/postgres" "$main/rust/crates/deep/src/a/b" "$main/rust/crates/top/src"
	cp "$here/seed.sh" "$here/cargo-mtimes.py" "$main/scripts/build/"
	printf '[workspace]\nresolver = "3"\nmembers = ["crates/deep", "crates/top"]\n' >"$main/rust/Cargo.toml"
	printf '[package]\nname = "deep"\nversion = "0.0.0"\nedition = "2024"\n' >"$main/rust/crates/deep/Cargo.toml"
	printf '[package]\nname = "top"\nversion = "0.0.0"\nedition = "2024"\n[features]\nextra = []\n[dependencies]\ndeep = { path = "../deep" }\n' >"$main/rust/crates/top/Cargo.toml"
	echo 'pub mod a { pub mod b { pub mod leaf; } }' >"$main/rust/crates/deep/src/lib.rs"
	echo 'pub fn value() -> &'"'"'static str { "one" }' >"$main/rust/crates/deep/src/a/b/leaf.rs"
	echo -n header1 >"$main/postgres/pg_sys_layout.inc"
	echo 'fn main() { print!("{} {} {}", deep::a::b::leaf::value(), include_str!("../../../../postgres/pg_sys_layout.inc"), cfg!(feature = "extra")) }' >"$main/rust/crates/top/src/main.rs"
	echo target >"$main/.gitignore"
	(cd "$main/rust" && cargo generate-lockfile -q)
	git -C "$main" init -q -b main && git -C "$main" add -A && git -C "$main" commit -q -m one
	sed -i.bak s/one/two/ "$main/rust/crates/deep/src/a/b/leaf.rs" && rm "$main/rust/crates/deep/src/a/b/leaf.rs.bak"
	git -C "$main" commit -q -a -m two
	git -C "$main" worktree add -q --detach "$new" HEAD^
	expect() { # OUTPUT WHAT CARGO-ARGS...
		local want=$1 what=$2 got; shift 2
		got=$(cd "$new/rust" && cargo run -q "$@") || return 1
		[[ $got == "$want" ]] || { echo "seed: $what is stale: '$got', not '$want'" >&2; return 1; }
	}
	(cd "$main/rust" && cargo build -q)
	"$new/scripts/build/seed.sh" >/dev/null
	[[ -d $new/rust/target/debug ]] || { echo "seed: the new worktree has no target" >&2; return 1; }
	[[ -d $new/rust/target/debug/build ]] || { echo "seed: the target has no crates" >&2; return 1; }
	expect 'one header1 false' 'a source older than the build of the donor'
	git -C "$new" checkout -q --detach main && expect 'two header1 false' 'a branch switch'
	# make has already created the directory of the profile
	rm -rf "$new/rust/target" && mkdir -p "$new/rust/target/debug" && "$new/scripts/build/seed.sh" >/dev/null
	! (cd "$new/rust" && cargo build 2>&1) | grep Compiling || { echo "seed: an equal tree was compiled again" >&2; return 1; }
	mkdir -p "$main/rust/target/sift-opt/build/crate" && echo "--remap-path-prefix=$main=." >"$main/rust/target/.rs-flags-sift-opt"
	"$new/scripts/build/seed.sh" >/dev/null
	[[ ! -e $new/rust/target/sift-opt/build ]] || { echo "seed: a build that names its checkout was copied" >&2; return 1; }
	expect 'two header1 true' 'a feature change' --features extra
	sed -i.bak s/two/three/ "$new/rust/crates/deep/src/a/b/leaf.rs" && expect 'three header1 false' 'an edit deep in a crate'
	echo -n header2 >"$new/postgres/pg_sys_layout.inc" && expect 'three header2 false' 'a header change'
	[[ $(cd "$main/rust" && cargo run -q) == 'two header1 false' ]] || { echo "seed: the donor changed" >&2; return 1; }
	echo "seed selftest: ok"
}

case ${1:-} in
	--selftest) selftest ;;
	*) seed "$@" ;;
esac
