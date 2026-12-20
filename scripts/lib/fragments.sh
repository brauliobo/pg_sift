# Shared reader for fragmented registration files (<file>.d/*).
# If PATH.d is a directory, concatenate its regular files in LC_ALL=C order;
# otherwise read PATH directly (keeps single-file test fixtures working).

frag_files() {
	local p=$1 d=$1.d f LC_ALL=C
	if [[ -d $d ]]; then
		for f in "$d"/*; do
			[[ -f $f ]] && printf '%s\n' "$f"
		done
	elif [[ -f $p ]]; then
		printf '%s\n' "$p"
	fi
}

frag_cat() {
	local p=$1 d=$1.d f LC_ALL=C files=()
	if [[ -d $d ]]; then
		for f in "$d"/*; do
			[[ -f $f ]] && files+=("$f")
		done
		(( ${#files[@]} )) && cat -- "${files[@]}"
	elif [[ -f $p ]]; then
		cat -- "$p"
	fi
}
