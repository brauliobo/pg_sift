#!/usr/bin/env bash
# Rebase the current branch over the commit that formatted every Rust file, with no conflict from the layout.
#   scripts/land/rebase-fmt.sh [TARGET [OLD_BASE]]
#   TARGET    what the branch ends on (origin/6.0); the last commit in its .git-blame-ignore-revs is the formatting commit
#   OLD_BASE  the commit the work of the branch starts after, when the branch still holds commits that landed in another form
#   scripts/land/rebase-fmt.sh --selftest
# 1. A plain rebase onto the parent of the formatting commit, in the old layout. A conflict here is one of code: resolve it, run git rebase --continue, then this script again.
# 2. Each commit is rebuilt on the formatting commit with its Rust files formatted: no merge, so no conflict, and each tree is the formatted tree of the original.
# 3. A plain rebase onto TARGET, in the new layout.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

die() { echo "rebase-fmt: $*" >&2; exit 1; }

# format_all DIR ID...: the blobs in DIR/out, formatted until rustfmt changes nothing: some files need two passes. Standard input keeps rustfmt out of the child modules
format_all() {
	local dir=$1 id; shift
	for id; do
		git cat-file blob "$id" >"$dir/out/$id.new"
		until cmp -s "$dir/out/$id.new" "$dir/out/$id"; do
			mv "$dir/out/$id.new" "$dir/out/$id"
			rustfmt --config-path "$dir/rustfmt.toml" <"$dir/out/$id" >"$dir/out/$id.new" || { echo "$id" >>"$dir/failed"; break; }
		done
	done
}

# format_blobs: the formatted blob of each blob id on standard input, in formatted[ID]
format_blobs() {
	local ids id new
	mapfile -t ids < <(sort -u)
	(( ${#ids[@]} )) || return 0
	mkdir -p "$tmp/out"
	printf '%s\n' "${ids[@]}" | xargs -P 8 -n 8 bash -c "$(declare -f format_all); format_all \"\$@\"" _ "$tmp"
	[[ ! -s $tmp/failed ]] || die "rustfmt cannot parse a file of these commits: $(while read -r id; do git log -1 --format='%h %s' --find-object="$id" "$fmt^..HEAD"; done <"$tmp/failed" | sort -u)"
	while read -r id new; do formatted[$id]=$new; done < <(paste -d' ' <(printf '%s\n' "${ids[@]}") <(printf "$tmp/out/%s\n" "${ids[@]}" | git hash-object -w --no-filters --stdin-paths))
}

# changes COMMIT: "mode blob path" of each path the commit changed, NUL-terminated; blob 000... is a deletion
changes() {
	local meta path mode blob
	while IFS= read -r -d '' meta && IFS= read -r -d '' path; do
		read -r _ mode _ blob _ <<<"$meta"
		printf '%s %s\t%s\0' "$mode" "$blob" "$path"
	done < <(git diff-tree -r -z --raw --no-abbrev --no-renames "$1^" "$1")
}

rebuild() {
	local c entry path meta mode blob tree parent=$fmt commits
	local -A formatted=() before=() after=()
	mapfile -t commits < <(git rev-list --reverse "$fmt^..HEAD")
	for c in "${commits[@]}"; do changes "$c" >"$tmp/$c"; done
	git show "$fmt:rustfmt.toml" >"$tmp/rustfmt.toml"
	while IFS=$'\t' read -r -d '' meta path; do before[$path]=${meta##* }; done < <(git ls-tree -r -z "$fmt^")
	while IFS=$'\t' read -r -d '' meta path; do after[$path]=${meta##* }; done < <(git ls-tree -r -z "$fmt")
	format_blobs < <(for c in "${commits[@]}"; do cat "$tmp/$c"; done | while IFS=$'\t' read -r -d '' meta path; do
		[[ $path == *.rs ]] || continue
		[[ $meta == 000000* ]] || echo "${meta##* }"
		[[ -z ${before[$path]:-} ]] || echo "${before[$path]}"
	done)
	export GIT_INDEX_FILE=$tmp/index
	git read-tree "$fmt"
	for c in "${commits[@]}"; do
		while IFS=$'\t' read -r -d '' meta path; do
			read -r mode blob <<<"$meta"
			if [[ $path == *.rs ]]; then
				[[ -z ${before[$path]:-} || ${formatted[${before[$path]}]} == "${after[$path]}" ]] || die "$(rustfmt --version) lays $path out differently from the formatting commit: put a newer rustfmt first in PATH"
				blob=${formatted[$blob]:-$blob}
			fi
			printf '%s %s\t%s\0' "${mode/000000/0}" "$blob" "$path"
		done <"$tmp/$c" | git update-index -z --index-info
		tree=$(git write-tree)
		[[ $tree != "$(git rev-parse "$parent^{tree}")" ]] || continue
		parent=$(GIT_AUTHOR_NAME=$(git log -1 --format=%an "$c") GIT_AUTHOR_EMAIL=$(git log -1 --format=%ae "$c") GIT_AUTHOR_DATE=$(git log -1 --format=%aI "$c") \
			git commit-tree "$tree" -p "$parent" < <(git log -1 --format=%B "$c"))
	done
	unset GIT_INDEX_FILE
	git reset -q --hard "$parent"
	echo "rebase-fmt: ${#commits[@]} commits rebuilt in the new layout"
}

main() {
	local target=${1:-origin/6.0} old=${2:-} fmt
	cd "$(git rev-parse --show-toplevel)"
	[[ -z $(git status --porcelain --untracked-files=no) ]] || die "commit your changes first"
	fmt=$(git show "$target:.git-blame-ignore-revs" 2>/dev/null | grep -E '^[0-9a-f]{40}$' | tail -n 1) || die "$target has no formatting commit in .git-blame-ignore-revs: fetch it first"
	tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
	if ! git merge-base --is-ancestor "$fmt" HEAD; then
		git rebase ${old:+--onto "$fmt^"} "${old:-$fmt^}" || die "resolve this conflict of code, finish with git rebase --continue, then run this script again (without OLD_BASE)"
		rebuild
	fi
	git rebase "$target"
}

selftest() {
	local self; self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0"); d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
	export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a@example.com GIT_COMMITTER_NAME=a GIT_COMMITTER_EMAIL=a@example.com
	cd "$d"; git init -q -b trunk .
	put() { printf 'pub fn add(\n    first: u64,\n    second: u64,\n) -> u64 {\n    first\n        + second\n        + %s\n}\n' "$1" >a.rs; }
	save() { git add . && git commit -q -m "$1"; }
	put 1; echo 'edition = "2024"' >rustfmt.toml; echo 1 >note; save base
	git checkout -q -b lane; put 2; printf 'fn  f( ) { }\n' >b.rs; save 'change the sum'; put 3; git rm -q note; save 'change it again'
	git checkout -q trunk; echo 'use_small_heuristics = "Max"' >>rustfmt.toml; save config; rustfmt a.rs; save format
	git rev-parse HEAD >.git-blame-ignore-revs; save 'record the format'
	git checkout -q lane; "$self" trunk >/dev/null 2>&1 || { echo "rebase-fmt: selftest: the rebase failed"; exit 1; }
	[[ $(cat a.rs) == $'pub fn add(first: u64, second: u64) -> u64 {\n    first + second + 3\n}' && $(cat b.rs) == 'fn f() {}' && ! -e note &&
		$(git log --format=%s trunk..) == $'change it again\nchange the sum' ]] || { echo "rebase-fmt: selftest: wrong result"; git log --stat --oneline; cat a.rs; exit 1; }
	echo "rebase-fmt: selftest ok"
}

if [[ ${1:-} == --selftest ]]; then selftest; else main "$@"; fi
