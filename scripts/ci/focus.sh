# shellcheck shell=bash
# The regression tests that execute the functions a change touched: scripts/focus/NAME.tsv (made by scripts/ci/focus-gen.sh with gcov: the tests of a function) and scripts/ci/focus-pins.tsv (the tests
# pinned to a file). `ci.sh affected --focus` and scripts/fast-gate.sh read them here. Sourced; REPO is the checkout.
# focus_tables: the tables of scripts/focus, NUL separated, in byte order (a test in a folder has its table in the folder)
focus_tables() {
	if [[ -n ${FOCUS_TABLES_FILE:-} ]]; then printf '%s\0' "$FOCUS_TABLES_FILE"; return; fi
	find "$REPO/scripts/focus" -name '*.tsv' -print0 | LC_ALL=C sort -z
}
# focus_unmeasured: the regression tests without a table yet. What they execute is unknown, so every selection has them; scripts/ci/focus-gen.sh --missing makes their tables
focus_unmeasured() {
	LC_ALL=C comm -23 <(cd "$REPO/test/sql" && find . -name '*.sql' | sed 's|^\./||; s|\.sql$||' | LC_ALL=C sort) <(focus_tables | xargs -0 cut -f1 | LC_ALL=C sort -u)
}
# focus_expand_pairs TOKEN...: expands FILE or FILE:FUNCTION through scripts/ci/moved-sources.tsv (moves, dir splits with prefix, old=new renames, transitively); emits ORIG_FILE<TAB>EXPANDED_TOKEN
focus_expand_pairs() {
	(( $# )) || return 0
	local mv="$REPO/scripts/ci/moved-sources.tsv"
	[[ -f $mv ]] || mv=/dev/null
	FOCUS_TOKS=$(printf '%s\n' "$@") awk -F'\t' '
		/^#/ || NF < 2 { next }
		{ m[++k] = $0 }
		END {
			n = split(ENVIRON["FOCUS_TOKS"], inp, "\n")
			for (i = 1; i <= n; i++) {
				if (inp[i] == "") continue
				orig = inp[i]; sub(/:.*/, "", orig)
				q_h = 1; q_t = 1; q[1] = inp[i]
				delete seen; seen[inp[i]] = 1
				while (q_h <= q_t) {
					cur = q[q_h++]
					print orig "\t" cur
					f = cur; fn = ""
					if (index(cur, ":")) { fn = substr(cur, index(cur, ":") + 1); f = substr(cur, 1, index(cur, ":") - 1) }
					for (j = 1; j <= k; j++) {
						split(m[j], r, "\t")
						if (substr(r[1], length(r[1])) == "/") { if (index(f, r[1]) != 1) continue }
						else if (f != r[1]) continue
						if (split(r[3], ren, "=") == 2) {
							if (fn == ren[2]) nxt = r[2] ":" ren[1]
							else if (fn == "") nxt = r[2]
							else continue
							if (!(nxt in seen)) { seen[nxt] = 1; q[++q_t] = nxt }
							continue
						}
						nxt = (fn == "" ? r[2] : r[2] ":" fn)
						if (!(nxt in seen)) { seen[nxt] = 1; q[++q_t] = nxt }
						if (fn != "" && r[3] != "" && index(fn, r[3]) == 1) {
							nxt = r[2] ":" substr(fn, length(r[3]) + 1)
							if (!(nxt in seen)) { seen[nxt] = 1; q[++q_t] = nxt }
						}
					}
				}
			}
		}' "$mv"
}
# focus_pins FILE...: regression tests pinned to FILE (or any moved alias of FILE) in scripts/ci/focus-pins.tsv
focus_pins() {
	(( $# )) || return 0
	local pairs
	pairs=$(focus_expand_pairs "$@")
	FOCUS_PAIRS=$pairs awk -F'\t' '
		BEGIN {
			n = split(ENVIRON["FOCUS_PAIRS"], lines, "\n")
			for (i = 1; i <= n; i++) {
				if (lines[i] == "") continue
				split(lines[i], p, "\t")
				f = p[2]; sub(/:.*/, "", f)
				want[f] = 1
			}
		}
		/^#/ || NF < 2 { next }
		$1 in want { m = split($2, t, " "); for (i = 1; i <= m; i++) if (t[i] != "" && !seen[t[i]]++) print t[i] }' "$REPO/scripts/ci/focus-pins.tsv"
}
# focus_select TOKEN...: a token is FILE or FILE:FUNCTION; "T TEST" for each regression test pinned to its file (first) or executing it (expanded through moved-sources.tsv), "H ORIG_FILE" for each hot function (=hot)
focus_select() {
	(( $# )) || return 0
	local pairs
	pairs=$(focus_expand_pairs "$@")
	{
		FOCUS_PAIRS=$pairs awk -F'\t' '
			BEGIN {
				n = split(ENVIRON["FOCUS_PAIRS"], lines, "\n")
				for (i = 1; i <= n; i++) {
					if (lines[i] == "") continue
					split(lines[i], p, "\t")
					f = p[2]; sub(/:.*/, "", f)
					want[f] = 1
				}
			}
			/^#/ || NF < 2 { next }
			$1 in want { m = split($2, t, " "); for (i = 1; i <= m; i++) if (t[i] != "") print "T " t[i] }' "$REPO/scripts/ci/focus-pins.tsv"
		focus_tables | FOCUS_PAIRS=$pairs xargs -0 awk -F'\t' '
			BEGIN {
				n = split(ENVIRON["FOCUS_PAIRS"], lines, "\n")
				for (i = 1; i <= n; i++) {
					if (lines[i] == "") continue
					split(lines[i], p, "\t")
					tok = p[2]; orig = p[1]
					want[tok] = 1
					if (index("\n" origs[tok] "\n", "\n" orig "\n") == 0) origs[tok] = (origs[tok] == "" ? orig : origs[tok] "\n" orig)
				}
			}
			$1 == "=hot" {
				m = split($2, h, " ")
				for (i = 1; i <= m; i++) if (h[i] in want) {
					k = split(origs[h[i]], o, "\n")
					for (j = 1; j <= k; j++) print "H " o[j]
				}
				next
			}
			{ m = split($2, h, " "); for (i = 1; i <= m; i++) if (h[i] in want) { print "T " $1; break } }'
		focus_unmeasured | sed 's/^/T /'
	} | awk '!seen[$0]++'
}
# focus_file_tests FILE...: the regression tests that execute any function of each file (or its moved aliases), the pinned ones first
focus_file_tests() {
	(( $# )) || return 0
	local f pat=() expanded=()
	mapfile -t expanded < <(focus_expand_pairs "$@" | cut -f2 | awk '!seen[$0]++')
	for f in ${expanded[@]+"${expanded[@]}"}; do pat+=(-e "$f:"); done
	{
		focus_pins "$@" | awk '{ print "0 " $0 }'
		(( ! ${#pat[@]} )) || { focus_tables | xargs -0 grep -hF ${pat[@]+"${pat[@]}"} || true; } | awk -F'\t' '$1 != "=hot" { print "1 " $1 }'
		focus_unmeasured | sed 's/^/2 /'
	} | LC_ALL=C sort -k1,1n -k2,2 | cut -d' ' -f2 | awk '!seen[$0]++'
}
# focus_tokens BASE: FILE:FUNCTION of every hunk of the diff against BASE in src/; the function is the last line at column 0 that starts like a definition before the hunk
focus_tokens() {
	local f l
	for f in $(cd "$REPO" && git diff --name-only --no-renames "$1" -- src); do
		[[ -f $REPO/$f ]] || continue
		git -C "$REPO" diff -U0 --no-renames "$1" -- "$f" | sed -n '/^@@ -0,0 /d; s/^@@ [^+]*+\([0-9]*\).*/\1/p' | while read -r l; do
			awk -v f="$f" -v l="$l" 'NR <= l && /^[A-Za-z_][A-Za-z0-9_]*\(/ { n = $0; sub(/\(.*/, "", n) } END { print f ":" (n == "" ? "*" : n) }' "$REPO/$f"
		done
	done | sort -u
}
