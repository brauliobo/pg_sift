# shellcheck shell=bash
# Neutral wording guard: this repository names no private product, machine or application domain, in a file (its name or its text), in the subject or body of a
# commit of the branch, or in the title or body of its pull request, and keeps to the naming vocabulary of test/README.md. The vocabulary is not in the repository:
# it is read from a private source, a file (NEUTRAL_VOCAB_FILE) or the text of a CI secret (NEUTRAL_VOCAB), with the sections
#   [denylist]  product-specific and machine names, one per line, matched case-insensitively as a substring
#   [words]     the vocabulary of an application domain and its schema, one per line, matched case-insensitively as whole words
#   [allow]     generic uses of these words that stay: path pattern, a tab, text pattern
#   [rename]    the rows of the naming vocabulary (scripts/check/apply-rename.py): a file that still holds an old name fails
# Without a vocabulary only the structural rules run (the part of this script that needs none) and the check passes: network addresses of private ranges, local
# domain names, home directories of a person and the hidden local directories of the user. scripts/check/neutral.allow lists the generic uses of those that stay
# (path and text patterns, with the reason). Loopback and unspecified addresses are not hits.
#
#   scripts/check/neutral.sh              the tracked files of the work tree, the commits of origin/main..HEAD (a branch without origin/main skips them; NEUTRAL_BASE=<ref> says where
#                                         the branch starts instead, as a landing does) and,
#                                         when NEUTRAL_PR_TITLE or NEUTRAL_PR_BODY is set, the pull request text (the CI passes them through the environment)
#   scripts/check/neutral.sh --selftest   the structural rules and the machinery, on a vocabulary made for the test
#
# A pass of the whole tree is kept per box (SIFT_NEUTRAL_CACHE, default ~/.cache/pg_sift/neutral) as the git tree it scanned, under the hash of the vocabulary and
# this script; the next run reads only the files that differ from that tree. CI (CI set) and SIFT_LINT_NOCACHE=1 read every file.
#
# SIFT_NEUTRAL_REQUIRED=1: no vocabulary loaded is exit 1 (land-local.sh sets it; CI and the nightly checks should too once the secret exists).
# Exit 1 with the file and line, the commit or the pull request part of every hit (the word itself is not printed).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
VOC=$(mktemp) PAT=$(mktemp) WORDS=$(mktemp) ALLOW=$(mktemp) REN=$(mktemp)
trap 'rm -f "$VOC" "$PAT" "$WORDS" "$ALLOW" "$REN"' EXIT
# load_vocab: split the private source into the lists; none of them when there is no source
load_vocab() {
	: >"$VOC"
	if [[ -n ${NEUTRAL_VOCAB_FILE:-} && -r ${NEUTRAL_VOCAB_FILE} ]]; then cat "$NEUTRAL_VOCAB_FILE" >"$VOC"
	elif [[ -n ${NEUTRAL_VOCAB:-} ]]; then printf '%s\n' "$NEUTRAL_VOCAB" >"$VOC"; fi
	section() { awk -v s="[$1]" '/^\[/ { on = ($0 == s); next } on && !/^#/ && NF' "$VOC"; }
	section denylist >"$PAT"; section words >"$WORDS"
	{ cat "$REPO/scripts/check/neutral.allow"; section allow; } >"$ALLOW"
	{ printf 'kind\told\tnew\tmode\tskip\twhat\n'; section rename; } >"$REN"
}
load_vocab
# require_vocab: with SIFT_NEUTRAL_REQUIRED=1 (a landing, a release check) a run that read no vocabulary or no rename table is an error: without them every rule that needs a name
# passes, and old column names went in unseen
require_vocab() {
	[[ ${SIFT_NEUTRAL_REQUIRED:-} == 1 ]] || return 0
	[[ -s $PAT && -s $WORDS && $(wc -l <"$REN") -gt 1 ]] || { echo "neutral: the vocabulary (denylist, words, rename table) is required and not loaded: set NEUTRAL_VOCAB_FILE or NEUTRAL_VOCAB"; return 1; }
}

# match: stdin holds a name of the denylist
match() { grep -q -i -F -f "$PAT"; }

# scan MODE [PATH LABEL]: the words and the addresses, minus the allowlist. names and files read NUL separated paths from stdin; text reads a message whose
# pseudo path (<commit>, <pr>) selects the rows of the allowlist; commits reads NUL separated records of a sha line and its message, and also the denylist
read -r -d '' PERL <<'EOF' || true
use strict; use warnings;
my ($mode, $words, $allow, $pat, $path, $label) = @ARGV;
open my $w, '<', $words or die "$words: $!"; chomp(my @w = <$w>); close $w;
my $words_alt = join '|', map { quotemeta } sort { length $b <=> length $a } grep { length } @w;
my $dom = length $words_alt ? qr/(?<![A-Za-z0-9])(?:$words_alt)(?![A-Za-z0-9])/i : qr/(?!)/;
my $oct = qr/[0-9]{1,3}/;
my $net = qr{\b(?:10(?:\.$oct){3}|192\.168(?:\.$oct){2}|172\.(?:1[6-9]|2[0-9]|3[01])(?:\.$oct){2})\b|\.(?:la[n]|w[g])\b|/home/[a-z]|/Users/[a-z]|~/\.local\b};
# a hit is a piece of the line before the allowlist removes anything, so a line or file that holds none of these pieces is not read further
my $maybe_dom = length $words_alt ? qr/(?:$words_alt)/i : undef;
my $maybe_net = qr{10\.[0-9]|192\.168\.|172\.[0-9]|\.la[n]|\.w[g]|/home/|/Users/|~/\.local};
my @allow;
open my $a, '<', $allow or die "$allow: $!";
while (<$a>) { chomp; next if /^#/ || !length; my ($p, $t) = split /\t/; push @allow, [qr/$p/, qr/$t/]; }
close $a;
my $bad = 0;
sub allowed { my ($p) = @_; [map { $_->[1] } grep { $p =~ $_->[0] } @allow] }
sub scan {
	my ($p, $line, $where, $texts) = @_;
	$texts //= allowed($p);
	$line =~ s/$_/ /g for @$texts;
	for ([$dom, 'a domain word'], [$net, 'a private address or host']) {
		next unless $line =~ $_->[0];
		print "neutral: $where holds $_->[1]\n"; $bad = 1;
	}
}
if ($mode eq 'text') {
	local $/; my $s = <STDIN>; my $n = 0;
	my $texts = allowed($path);
	scan($path, $_, "$label, line " . ++$n, $texts) for split /\r?\n/, $s;
} elsif ($mode eq 'commits') {
	open my $d, '<', $pat or die "$pat: $!"; chomp(my @deny = map { lc } <$d>); close $d;
	my $texts = allowed('<commit>');
	local $/ = "\0";
	while (my $r = <STDIN>) {
		chomp $r;
		my ($sha, $msg) = split /\n/, $r, 2;
		my $where = 'commit ' . substr($sha, 0, 9);
		my $lc = lc($msg // '');
		if (grep { index($lc, $_) >= 0 } @deny) { print "neutral: $where holds a name of the denylist\n"; $bad = 1; next }
		my $n = 0;
		scan('<commit>', $_, "$where, line " . ++$n, $texts) for split /\r?\n/, $msg // '';
	}
} else {
	local $/ = "\0";
	while (my $f = <STDIN>) {
		chomp $f;
		if ($mode eq 'names') { scan($f, $f, "the name of $f"); next }
		open my $fh, '<:raw', $f or next;
		my $texts = allowed($f);
		my $all = do { local $/; <$fh> };
		close $fh;
		next unless $all =~ $maybe_net || ($maybe_dom && $all =~ $maybe_dom);
		my $n = 0;
		for (split /\n/, $all) {
			$n++;
			next unless /$maybe_net/ || ($maybe_dom && /$maybe_dom/);
			scan($f, $_, "$f:$n", $texts);
		}
	}
}
exit $bad;
EOF
scan() { perl -e "$PERL" "$1" "$WORDS" "$ALLOW" "$PAT" "${2:-}" "${3:-}"; }

# check_text PATH LABEL: stdin holds a commit message or a pull request part
check_text() {
	local t; t=$(cat)
	! match <<<"$t" || { echo "neutral: $2 holds a name of the denylist"; return 1; }
	printf '%s\n' "$t" | scan text "$1" "$2"
}

check_pr() {
	local bad=0
	[[ -z ${NEUTRAL_PR_TITLE+x} ]] || printf '%s' "$NEUTRAL_PR_TITLE" | check_text '<pr>' "the pull request title" || bad=1
	[[ -z ${NEUTRAL_PR_BODY+x} ]] || printf '%s' "$NEUTRAL_PR_BODY" | check_text '<pr>' "the pull request body" || bad=1
	return $bad
}

# no_match_ok CMD...: git grep exits 1 when no file matches (the files that differ from the cached tree were all deleted, or are binary); under pipefail that failed the
# check with nothing printed. Any other exit is an error and says so.
no_match_ok() {
	local rc=0
	"$@" || rc=$?
	(( rc <= 1 )) || echo "neutral: internal error: '${*:1:3} ...' exited $rc"
	(( rc <= 1 ))
}

# the files to read: all, or those that differ from the tree of the last pass (a work tree change is a difference); sets CLEAN to the file that remembers the pass
changed_files() {
	local last tag
	CLEAN= CHANGED=()
	[[ -z ${CI:-} && -z ${SIFT_LINT_NOCACHE:-} ]] || return 1
	tag=$(cat "$REPO/scripts/check/neutral.sh" "$VOC" "$REPO/scripts/check/neutral.allow" | "$REPO/scripts/build/sha256.sh" | cut -c1-24)
	CLEAN=${SIFT_NEUTRAL_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/pg_sift/neutral}/$tag
	mkdir -p "$(dirname "$CLEAN")" 2>/dev/null || { CLEAN=; return 1; }
	last=$(cat "$CLEAN" 2>/dev/null) && git cat-file -e "$last^{tree}" 2>/dev/null || return 1
	mapfile -d '' -t CHANGED < <(git diff --name-only -z --no-renames "$last" --) || return 1
}

check_repo() {
	local bad=0 base names f tree only=0 todo=()
	cd "$REPO"
	require_vocab || return 1
	if changed_files; then only=1; fi
	names=$(git ls-files)
	if [[ -s $PAT ]]; then
		if match <<<"$names"; then echo "neutral: a file name holds a name of the denylist"; bad=1; fi
		git grep -I -i -n -F -f "$PAT" -- . ':(exclude)scripts/check/neutral.allow' | cut -d: -f1,2 | sed 's/^/neutral: a name of the denylist at /' | grep . && bad=1
	fi
	git ls-files -z | scan names || bad=1
	if (( ! only )); then
		no_match_ok git grep -I -l -z -e '' -- . ':(exclude)scripts/check/neutral.allow' | scan files || bad=1
	else
		for f in ${CHANGED[@]+"${CHANGED[@]}"}; do
			[[ $f == scripts/check/neutral.allow ]] || todo+=("$f")
		done
		(( ${#todo[@]} == 0 )) || no_match_ok git --literal-pathspecs grep -I -l -z -e '' -- ${todo[@]+"${todo[@]}"} | scan files || bad=1
	fi
	# the naming vocabulary: no file holds a name it replaced (it needs the rows of the [rename] section)
	if [[ $(wc -l <"$REN") -gt 1 ]]; then "$REPO/scripts/check/apply-rename.py" --map "$REN" --check . || bad=1; fi
	# the commits of the branch only: the history before it is not judged. NEUTRAL_BASE (a landing sets it to the tip it lands on) names where the branch starts, where
	# origin/main would be the merge base: the same rule, on the commits that are new
	if [[ -n ${NEUTRAL_BASE:-} ]]; then
		base=$(git rev-parse --verify -q "$NEUTRAL_BASE^{commit}") || { echo "neutral: NEUTRAL_BASE=$NEUTRAL_BASE is not a commit"; return 1; }
	else
		base=$(git merge-base origin/main HEAD 2>/dev/null) || base=
	fi
	if [[ -n $base ]]; then git log -z --format='%H%n%B' "$base..HEAD" | scan commits || bad=1; fi
	check_pr || bad=1
	# a whole tree that passed is the tree to compare with next time (not with a change in the work tree, which the next run reads again anyway)
	if (( ! bad )) && [[ -n $CLEAN ]] && git diff --quiet && tree=$(git write-tree 2>/dev/null); then echo "$tree" >"$CLEAN.$$" && mv "$CLEAN.$$" "$CLEAN"; fi
	return $bad
}

selftest() {
	local w bad=0 n=0 nw=0 ip home host i
	unset NEUTRAL_PR_TITLE NEUTRAL_PR_BODY NEUTRAL_VOCAB_FILE SIFT_NEUTRAL_REQUIRED NEUTRAL_BASE
	# a vocabulary made for the test: the machinery does not depend on the real one
	NEUTRAL_VOCAB=$({
		echo '[denylist]'; for i in $(seq 1 10); do echo "zzbrand${i}x"; done
		echo '[words]'; for i in $(seq 1 20); do echo "zzword${i}x"; done
		printf '[allow]\nbench/steps/cell\\.py\t@zzword1x\n^<(commit|pr)>$\tzzword3x\n[rename]\ncolumn\tzzold_id\tzznew_id\tW\t\ttest\n'
	}) load_vocab
	# fails WHAT PATH TEXT: the line is flagged; passes: it is not
	fails() { printf '%s\n' "$3" | scan text "$2" "$1" >/dev/null && { echo "FAIL: $1 is not flagged"; bad=1; } || true; }
	passes() { printf '%s\n' "$3" | scan text "$2" "$1" >/dev/null || { echo "FAIL: $1 is flagged"; bad=1; }; }
	while IFS= read -r w; do
		n=$((n + 1))
		match <<<"x ${w^^} y" || { echo "FAIL: the name $n of the denylist is not matched"; bad=1; }
	done <"$PAT"
	while IFS= read -r w; do
		nw=$((nw + 1))
		fails "the word $nw of the vocabulary" test/sql/x.sql "select 1 -- ${w^^}, $w."
	done <"$WORDS"
	(( n >= 10 && nw >= 20 )) || { echo "FAIL: the lists hold $n and $nw entries"; bad=1; }
	if match <<<"fact table, orders, dim_a_id, group_members, set filter, membership table, CREATE SUBSCRIPTION, source_identity"; then
		echo "FAIL: a neutral sample matches the denylist"; bad=1
	fi
	passes "a neutral text" test/sql/x.sql "fact table, orders, dim_a_id, group_members, set filter, membership table, source_identity, 127.0.0.1, 0.0.0.0, ::1, localhost"
	# the allowlist: a row selects a path and a text; the same text elsewhere, or next to a forbidden word, is a hit
	passes "an allowed use in its file" bench/steps/cell.py "    @zzword1x"
	fails "the same use in another file" bench/steps/other.py "    @zzword1x"
	fails "an allowed use next to a forbidden word" bench/steps/cell.py "    @zzword1x # zzword2x"
	passes "a word allowed in a commit message" '<commit>' "address zzword3x of the plan"
	fails "the same text in a file" x/sample.md "address zzword3x of the plan"
	# the addresses: private ranges, local domain names and home directories fail; loopback and the inet test data pass
	ip=$(printf '%s.%s.%s.%s' 10 1 2 3); home=/home; host=$(printf 'box.%s' lan)
	fails "a private address" x/sample.md "connect to $ip"
	fails "a private 192 address" test/x.sql "connect to $(printf '%s.%s.%s.%s' 192 168 7 7)"
	fails "a private 172 address" scripts/x.sh "connect to $(printf '%s.%s.%s.%s' 172 20 0 9)"
	fails "a local domain name" scripts/x.sh "ssh $host"
	fails "a second local domain name" scripts/x.sh "ssh $(printf 'box.%s' wg)"
	fails "a hidden local directory of the user" x/sample.md "see $(printf '~/.%s/state/x' local)"
	fails "a home directory" scripts/x.sh "cd $home/someone/src"
	fails "a test address outside the data" test/sql/x.sql "select '$(printf '%s.%s.%s.%s' 10 0 7 9)'::inet"
	passes "the inet test data" test/sql/x.sql "select '$(printf '%s.%s.%s.%s' 10 0 0 1)/24'::inet"
	# the text of a commit or a pull request
	w=$(head -n1 "$PAT"); ip=$(printf '%s.%s.%s.%s' 10 1 2 3)
	( check_text '<commit>' "commit x" <<<"ci: neutral: a $w" ) >/dev/null 2>&1 && { echo "FAIL: a commit with a name of the denylist passes"; bad=1; }
	( check_text '<commit>' "commit x" <<<"ci: neutral: describe the change" ) >/dev/null 2>&1 || { echo "FAIL: a neutral commit is flagged"; bad=1; }
	( NEUTRAL_PR_TITLE="ci: a $w" check_pr ) >/dev/null 2>&1 && { echo "FAIL: a pull request title with a name passes"; bad=1; }
	( NEUTRAL_PR_BODY=$'summary\nthe '"$(head -n1 "$WORDS")"' table' check_pr ) >/dev/null 2>&1 && { echo "FAIL: a pull request body with a domain word passes"; bad=1; }
	( NEUTRAL_PR_BODY="a body to $ip" check_pr ) >/dev/null 2>&1 && { echo "FAIL: a pull request body with an address passes"; bad=1; }
	( NEUTRAL_PR_TITLE="ci: neutral: describe the change" NEUTRAL_PR_BODY=$'summary\n\nthe plan of the change' check_pr ) >/dev/null 2>&1 || { echo "FAIL: a neutral pull request is flagged"; bad=1; }
	( unset NEUTRAL_PR_TITLE NEUTRAL_PR_BODY; check_pr ) || { echo "FAIL: no pull request text is flagged"; bad=1; }
	# the old names of the naming vocabulary: a file that holds one fails the idempotence check of the engine, a file with the new name passes
	d=$(mktemp -d); mkdir -p "$d/test/sql"
	printf 'select zznew_id from t;\n' >"$d/test/sql/ok.sql"
	"$REPO/scripts/check/apply-rename.py" --map "$REN" --check "$d" >/dev/null 2>&1 || { echo "FAIL: a file with the new name is flagged by the rename check"; bad=1; }
	printf 'select zzold_id from t;\n' >"$d/test/sql/old.sql"
	"$REPO/scripts/check/apply-rename.py" --map "$REN" --check "$d" >/dev/null 2>&1 && { echo "FAIL: a file with an old name passes the rename check"; bad=1; }
	rm -rf "$d"
	# SIFT_NEUTRAL_REQUIRED: a run that read no vocabulary is an error, one that read it is not (a landing without the vocabulary used to pass without reading the rename table)
	# (the cases that empty the vocabulary come after the one that needs it: they share its files)
	( SIFT_NEUTRAL_REQUIRED=1 require_vocab ) >/dev/null 2>&1 || { echo "FAIL: the vocabulary of the test is refused when it is required"; bad=1; }
	( export SIFT_NEUTRAL_REQUIRED=1; NEUTRAL_VOCAB= load_vocab; require_vocab ) >/dev/null 2>&1 && { echo "FAIL: no vocabulary passes when it is required"; bad=1; }
	( NEUTRAL_VOCAB= load_vocab; require_vocab ) >/dev/null 2>&1 || { echo "FAIL: no vocabulary is refused when it is not required"; bad=1; }
	# no vocabulary: only the structural rules run and nothing else is flagged
	( NEUTRAL_VOCAB= load_vocab; printf '%s\n' "zzword1x zzbrand1x" | scan text x/sample.md x >/dev/null ) || { echo "FAIL: a text is flagged without a vocabulary"; bad=1; }
	# the pass cache: files deleted since the cached tree are not a failure (git grep finds nothing in them), a hit in a file changed since is still one
	d=$(mktemp -d); mkdir -p "$d/scripts/check" "$d/scripts/build"
	cp "$REPO/scripts/check/neutral.sh" "$REPO/scripts/check/neutral.allow" "$d/scripts/check/"
	cp "$REPO/scripts/build/sha256.sh" "$d/scripts/build/"
	printf 'one\n' >"$d/a.txt"; printf 'two\n' >"$d/b.txt"
	g() { git -C "$d" -c user.name=t -c user.email=t@t "$@"; }
	g init -q; g add -A; g commit -q -m x
	w=$(printf 'zz%sx' cache); printf '[denylist]\n%s\n[words]\n%s\n' "${w}brand" "$w" >"$d/vocab"
	nc() { ( cd "$d" && SIFT_NEUTRAL_CACHE=$d/cache NEUTRAL_VOCAB_FILE=$d/vocab "$d/scripts/check/neutral.sh" ); }
	nc >/dev/null 2>&1 || { echo "FAIL: a clean tree is flagged"; bad=1; }
	g rm -q b.txt
	nc >/dev/null 2>&1 || { echo "FAIL: a tree that differs from the cached one only by a deleted file is flagged"; bad=1; }
	printf '%s\n' "$w" >"$d/a.txt"
	nc >/dev/null 2>&1 && { echo "FAIL: a changed file with a domain word passes with the cache"; bad=1; }
	# NEUTRAL_BASE: the commit messages after it are judged, the ones before it are not, and a base that is no commit is an error
	printf 'one\n' >"$d/a.txt"; g add a.txt; g commit -q -m y
	g commit -q --allow-empty -m "ci: neutral: a $w"
	NEUTRAL_BASE=HEAD~1 nc >/dev/null 2>&1 && { echo "FAIL: a commit message with a domain word after NEUTRAL_BASE passes"; bad=1; }
	g commit -q --allow-empty -m "ci: neutral: a neutral change" -m "the ${w}brand plan"
	grep -q "commit $(g rev-parse --short=9 HEAD) holds a name of the denylist" <<<"$(NEUTRAL_BASE=HEAD~1 nc 2>&1)" || { echo "FAIL: a commit message with a name of the denylist passes"; bad=1; }
	grep -q "commit $(g rev-parse --short=9 HEAD~1), line 1 holds a domain word" <<<"$(NEUTRAL_BASE=HEAD~2 nc 2>&1)" || { echo "FAIL: a domain word in an older commit of the range passes"; bad=1; }
	NEUTRAL_BASE=HEAD nc >/dev/null 2>&1 || { echo "FAIL: a commit message before NEUTRAL_BASE is judged"; bad=1; }
	NEUTRAL_BASE=no-such-ref nc >/dev/null 2>&1 && { echo "FAIL: a NEUTRAL_BASE that is no commit passes"; bad=1; }
	rm -rf "$d"
	(( bad )) || echo "neutral-selftest: $n names and $nw words flagged, the allowlist, the addresses, the commit and pull request text, no vocabulary"
	return $bad
}

case ${1:-} in
	--selftest) selftest ;;
	"") check_repo && echo "neutral: ok" || { echo "neutral: FAILED, the lines above name the file and the rule; none means a defect of this script"; exit 1; } ;;
	*) sed -n '2,16p' "$0"; exit 1 ;;
esac
