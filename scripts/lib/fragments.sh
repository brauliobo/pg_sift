# Shared reader for fragmented registration files (<file>.d/*).
# If PATH.d is a directory, concatenate its regular files in LC_ALL=C order;
# otherwise read PATH directly (keeps single-file test fixtures working).

frag_files() {
	local p=$1 d=$1.d
	if [[ -d $d ]]; then
		LC_ALL=C find "$d" -maxdepth 1 -type f | LC_ALL=C sort
	elif [[ -f $p ]]; then
		printf '%s\n' "$p"
	fi
}

frag_cat() {
	local f
	while IFS= read -r f; do
		[[ -n $f ]] && cat -- "$f"
	done < <(frag_files "$1")
}
