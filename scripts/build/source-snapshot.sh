# shellcheck shell=bash
# Copy current tracked and nonignored untracked sources without Git history.
# The caller owns the destination and its lifecycle.
copy_git_sources() {
	local tar_bin=tar
	command -v gtar >/dev/null 2>&1 && tar_bin=gtar
	# On macOS, bsdtar -xf stops at the EOF zero blocks before draining the
	# rest of the 10 KB blocking buffer, causing bsdtar -cf to hit EPIPE
	# ("tar: Write error") under pipefail. Prefer gtar when installed, disable
	# AppleDouble xattrs, and drain any trailing padding before closing stdin.
	( cd "$1" && git ls-files -z --cached --others --exclude-standard | COPYFILE_DISABLE=1 "$tar_bin" --null -T - -cf - ) |
		( rc=0; "$tar_bin" -C "$2" -xf - || rc=$?; cat >/dev/null; exit "$rc" ) || return $?
	if [[ -e "$1/.git" && -x "$1/scripts/build/id.sh" ]]; then
		local id
		id=$("$1/scripts/build/id.sh" "$1") && [[ -n $id && $id != unknown ]] && printf '%s\n' "$id" >"$2/BUILD_ID"
	fi
}
# drop_build DIR: the objects and the module a private copy of the tree built, once its library is installed under the job's root: 110 MB of the scratch for each flavor
# (hardened, the release library) that nothing reads again
drop_build() {
	find "$1" -type f \( -name '*.o' -o -name '*.d' -o -name 'libsift_rs.a' \) -not -path '*/.git/*' -delete
	find "$1" -maxdepth 1 -type f \( -name '*.so' -o -name '*.dylib' \) -delete
	rm -rf "$1/rust/target"
}
