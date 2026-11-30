#!/usr/bin/env bash
# The signed APT and DNF repositories of a release, as one static tree for GitHub Pages.
#
#   packaging/repo/build-apt-dnf-repo.sh build PKGDIR SITEDIR    PKGDIR holds the .deb and .rpm files of the release (scripts/package/run.sh names)
#   packaging/repo/build-apt-dnf-repo.sh verify SITEDIR          every package of PGS x ARCHES (of VERSION when set) is there, listed, hashed, signed and on the page
#   packaging/repo/build-apt-dnf-repo.sh --selftest              builds and verifies a repository of empty packages with a throwaway key
#
# SITEDIR/apt    pool/main/p/pg-sift/*.deb, dists/stable/{Release,InRelease,Release.gpg,main/binary-{amd64,arm64}/Packages{,.gz}}, pg_sift.gpg
# SITEDIR/rpm    el/{x86_64,aarch64}/ and amzn2023/{x86_64,aarch64}/ (each a createrepo_c repository, repomd.xml signed, the .rpm signed), pg_sift-*.repo
# SITEDIR/pg_sift.asc   the public key (ASCII armor)
# SITEDIR/index.html    the install commands, the key fingerprint and every package (index.html.tmpl); .nojekyll serves the tree as it is
#
# An .rpm of another family (an older release's) is left out with a note; verify still requires the whole matrix.
# Environment: GPG_KEY_ID (the signing key, in GNUPGHOME), GPG_PASSPHRASE (empty: no passphrase), BASE_URL (where SITEDIR is served, for the .repo files
# and the page), GH_REPO (owner/name, for the links of the page), VERSION (verify: the release whose packages must all be there),
# PGS, ARCHES, AMZN_PGS (the defaults of scripts/package/run.sh: the majors and architectures a release must carry), SUITE (stable), SOURCE_DATE_EPOCH (the
# date of Release, of the repodata revision and of every signature, so that the same packages and key give the same tree, byte for byte).
set -euo pipefail
export LC_ALL=C

PGS=${PGS:-17 18 19}
ARCHES=${ARCHES:-x86_64 aarch64}
AMZN_PGS=${AMZN_PGS:-17 18}
SUITE=${SUITE:-stable}
BASE_URL=${BASE_URL:-https://OWNER.github.io/pg_sift}
GH_REPO=${GH_REPO:-OWNER/pg_sift}
SDE=${SOURCE_DATE_EPOCH:-0}
POOL=pool/main/p/pg-sift

die() { echo "build-apt-dnf-repo: $*" >&2; exit 1; }
deb_arch() { case $1 in x86_64) echo amd64 ;; aarch64) echo arm64 ;; *) die "unknown architecture $1" ;; esac; }
rpm_family() { case $1 in *.el9.*) echo el ;; *.amzn2023.*) echo amzn2023 ;; *) return 1 ;; esac; }
rpm_arch() { local a=${1%.rpm}; echo "${a##*.}"; }
date_rfc() { date -u -d "@$SDE" '+%a, %d %b %Y %H:%M:%S UTC'; }

PASSFILE=''
SCRATCH=''
SIGTIME=''
# every signature carries the time SOURCE_DATE_EPOCH (or the key's creation, if later): an RSA signature of the same bytes at the same time is the same
sig_time() { local c; c=$(gpg --batch --with-colons --list-keys "$GPG_KEY_ID" | awk -F: '/^pub/ {print $6; exit}'); echo "$((SDE > c ? SDE : c))"; }
init_passphrase() { # the passphrase goes through a private file, never an argument that ps shows
	[[ -z ${GPG_PASSPHRASE:-} ]] && return 0
	PASSFILE=$(mktemp) && chmod 600 "$PASSFILE" && printf '%s' "$GPG_PASSPHRASE" >"$PASSFILE" && trap 'rm -f "$PASSFILE"' EXIT
}
gpg_sign() {
	local a=(--batch --yes --quiet --pinentry-mode loopback --faked-system-time "$SIGTIME!" --default-key "${GPG_KEY_ID:?GPG_KEY_ID names the signing key}")
	[[ -z $PASSFILE ]] || a+=(--passphrase-file "$PASSFILE")
	gpg "${a[@]}" "$@"
}

apt_build() { # PKGDIR SITE
	local pkgs=$1 apt=$2/apt arch dist
	dist=$apt/dists/$SUITE
	mkdir -p "$apt/$POOL"
	find "$pkgs" -maxdepth 1 -name '*.deb' -print0 | sort -z | xargs -0 -r cp -t "$apt/$POOL"
	for arch in $ARCHES; do
		arch=$(deb_arch "$arch")
		mkdir -p "$dist/main/binary-$arch"
		(cd "$apt" && dpkg-scanpackages --multiversion --arch "$arch" pool /dev/null 2>/dev/null) >"$dist/main/binary-$arch/Packages"
		gzip -n -9 -c "$dist/main/binary-$arch/Packages" >"$dist/main/binary-$arch/Packages.gz"
	done
	{
		echo "Origin: pg_sift"; echo "Label: pg_sift"; echo "Suite: $SUITE"; echo "Codename: $SUITE"; echo "Date: $(date_rfc)"
		echo "Architectures: $(for a in $ARCHES; do deb_arch "$a"; done | tr '\n' ' ' | sed 's/ $//')"; echo "Components: main"
		echo "Description: pg_sift packages for PostgreSQL ${PGS// /, }"; echo "SHA256:"
		(cd "$dist" && find main -type f | sort | while read -r f; do printf ' %s %d %s\n' "$(sha256sum <"$f" | cut -d' ' -f1)" "$(stat -c %s "$f")" "$f"; done)
	} >"$dist/Release"
	gpg_sign --clearsign -o "$dist/InRelease" "$dist/Release"
	gpg_sign --armor --detach-sign -o "$dist/Release.gpg" "$dist/Release"
	gpg --batch --export "$GPG_KEY_ID" >"$apt/pg_sift.gpg"
}

rpm_sign() { # FILE...
	local f
	for f in "$@"; do
		rpmsign --addsign --define "__gpg $(command -v gpg)" --define "_gpg_name $GPG_KEY_ID" --define "__gpg_sign_cmd %{__gpg} gpg --batch --no-verbose --no-armor --pinentry-mode loopback --faked-system-time $SIGTIME! \
${PASSFILE:+--passphrase-file $PASSFILE }--no-secmem-warning -u \"%{_gpg_name}\" -sbo %{__signature_filename} --digest-algo sha256 %{__plaintext_filename}" "$f" >/dev/null
	done
}

rpm_build() { # PKGDIR SITE
	local pkgs=$1 rpm=$2/rpm f fam arch dir
	mkdir -p "$rpm"
	while IFS= read -r -d '' f; do
		fam=$(rpm_family "$(basename "$f")") || { echo "left out $(basename "$f"): neither an el9 nor an amzn2023 package"; continue; }
		arch=$(rpm_arch "$(basename "$f")")
		mkdir -p "$rpm/$fam/$arch" && cp "$f" "$rpm/$fam/$arch/"
	done < <(find "$pkgs" -maxdepth 1 -name '*.rpm' -print0 | sort -z)
	for dir in "$rpm"/*/*/; do
		rpm_sign "$dir"*.rpm
		touch -d "@$SDE" "$dir"*.rpm   # primary.xml records the file time of each package
		createrepo_c --quiet --no-database --revision "$SDE" --set-timestamp-to-revision "$dir"
		gpg_sign --armor --detach-sign -o "$dir/repodata/repomd.xml.asc" "$dir/repodata/repomd.xml"
	done
	for fam in el amzn2023; do
		[[ -d $rpm/$fam ]] || continue
		cat >"$rpm/pg_sift-$fam.repo" <<EOF
[pg_sift]
name=pg_sift for $fam
baseurl=$BASE_URL/rpm/$fam/\$basearch
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=$BASE_URL/pg_sift.asc
EOF
	done
	gpg --batch --armor --export "$GPG_KEY_ID" >"$2/pg_sift.asc"
}

build() { # PKGDIR SITE
	[[ -d $1 ]] || die "$1 is not a directory"
	init_passphrase
	SIGTIME=$(sig_time)
	rm -rf "$2" && mkdir -p "$2"
	apt_build "$1" "$2"
	rpm_build "$1" "$2"
	[[ -s $2/pg_sift.asc ]] || gpg --batch --armor --export "$GPG_KEY_ID" >"$2/pg_sift.asc"
	page "$2"
	echo "built $2: $(find "$2" -name '*.deb' | wc -l) deb, $(find "$2" -name '*.rpm' | wc -l) rpm, key $(key_fpr "$2/pg_sift.asc")"
}

key_fpr() { gpg --batch --with-colons --show-keys "$1" 2>/dev/null | awk -F: '/^fpr/ {print $10; exit}'; } # KEYFILE: its primary fingerprint
links() { # SITE RELDIR GLOB: a link to each file, newest first
	find "$1/$2" -maxdepth 1 -name "$3" -printf '%f\n' 2>/dev/null | sort -Vr | sed "s|.*|<a href=\"$2/&\">&</a>|" | paste -sd ' ' -
}
pkg_table() { # SITE DIR GLOB MAJORS: one row per major, one column per architecture; @A@ is the architecture, @D@ its Debian name, @M@ the major
	local m a d g
	printf '<table>\n<tr><th>PostgreSQL</th>'; for a in $ARCHES; do printf '<th>%s</th>' "$a"; done; printf '</tr>\n'
	for m in $4; do
		printf '<tr><td>%s</td>' "$m"
		for a in $ARCHES; do
			d=${2//@A@/$a} g=${3//@M@/$m}; g=${g//@A@/$a}; g=${g//@D@/$(deb_arch "$a")}
			printf '<td>%s</td>' "$(links "$1" "$d" "$g")"
		done
		printf '</tr>\n'
	done
	printf '</table>'
}
majors() { find "$1" -name "$2" -printf '%f\n' 2>/dev/null | sed -n "$3" | sort -nu | tr '\n' ' '; } # DIR GLOB SED
rpm_table() { pkg_table "$1" "rpm/$2/@A@" 'pg_sift_@M@-*.@A@.rpm' "$(majors "$1/rpm/$2" '*.rpm' 's/^pg_sift_\([0-9]*\)-.*/\1/p')"; } # SITE FAMILY
page() { # SITE: index.html and .nojekyll, the same bytes for the same packages, key and SOURCE_DATE_EPOCH
	local s=$1 h
	h=$(<"$(dirname "$0")/index.html.tmpl")
	sub() { h=${h//"@$1@"/"$2"}; }
	sub APT_TABLE "$(pkg_table "$s" "apt/$POOL" 'postgresql-@M@-pg-sift_*_@D@.deb' "$(majors "$s/apt/$POOL" '*.deb' 's/^postgresql-\([0-9]*\)-pg-sift_.*/\1/p')")"
	sub EL_TABLE "$(rpm_table "$s" el)"
	sub AMZN_TABLE "$(rpm_table "$s" amzn2023)"
	sub VERSION "$(find "$s/apt/$POOL" -name '*.deb' -printf '%f\n' | sed -n 's/^postgresql-[0-9]*-pg-sift_\([^-]*\)-.*/\1/p' | sort -V | tail -n 1)"
	sub UPDATED "$(date -u -d "@$SDE" '+%Y-%m-%d %H:%M UTC')"
	sub FINGERPRINT "$(key_fpr "$s/pg_sift.asc")"
	sub PGS "${PGS// /, }"; sub AMZN_PGS "${AMZN_PGS// /, }"; sub SUITE "$SUITE"; sub BASE_URL "$BASE_URL"
	sub IMAGE "${GH_REPO,,}"; sub GH_OWNER "${GH_REPO%%/*}"; sub GH_REPO "$GH_REPO"
	printf '%s\n' "$h" >"$s/index.html"
	: >"$s/.nojekyll"
}

need() { [[ -e $1 ]] || bad+=("missing $1"); } # bad is the caller's array

verify_apt() { # SITE
	local apt=$1/apt dist pg arch darch f want
	dist=$apt/dists/$SUITE
	gpgv --keyring "$apt/pg_sift.gpg" "$dist/InRelease" >/dev/null 2>&1 || bad+=("InRelease is not signed by apt/pg_sift.gpg")
	gpgv --keyring "$apt/pg_sift.gpg" "$dist/Release.gpg" "$dist/Release" >/dev/null 2>&1 || bad+=("Release.gpg does not verify Release")
	for arch in $ARCHES; do
		darch=$(deb_arch "$arch")
		for f in Packages Packages.gz; do
			need "$dist/main/binary-$darch/$f"
			want=$(sha256sum <"$dist/main/binary-$darch/$f" | cut -d' ' -f1)
			grep -q " $want .* main/binary-$darch/$f\$" "$dist/Release" || bad+=("Release lists another hash for main/binary-$darch/$f")
		done
		for pg in $PGS; do
			f=$(find "$apt/$POOL" -name "postgresql-$pg-pg-sift_${VERSION:-*}-*_$darch.deb" | sort -V | tail -n 1)
			[[ -n $f ]] || { bad+=("no postgresql-$pg-pg-sift ${VERSION:-} deb for $darch"); continue; }
			grep -q "^Filename: $POOL/$(basename "$f")\$" "$dist/main/binary-$darch/Packages" || bad+=("$(basename "$f") is not in Packages")
			grep -q "^SHA256: $(sha256sum <"$f" | cut -d' ' -f1)\$" "$dist/main/binary-$darch/Packages" || bad+=("Packages has another SHA256 for $(basename "$f")")
		done
	done
}

verify_rpm() { # SITE
	local rpm=$1/rpm tmp pg arch fam pgs f
	tmp=$(mktemp -d) && mkdir "$tmp/gnupg" && chmod 700 "$tmp/gnupg"
	rpmkeys --dbpath "$tmp/db" --import "$1/pg_sift.asc"
	GNUPGHOME=$tmp/gnupg gpg --batch --quiet --import "$1/pg_sift.asc" 2>/dev/null
	for fam in el amzn2023; do
		pgs=$PGS; [[ $fam == amzn2023 ]] && pgs=$AMZN_PGS
		for arch in $ARCHES; do
			need "$rpm/$fam/$arch/repodata/repomd.xml"
			GNUPGHOME=$tmp/gnupg gpg --batch --verify "$rpm/$fam/$arch/repodata/repomd.xml.asc" "$rpm/$fam/$arch/repodata/repomd.xml" >/dev/null 2>&1 ||
				bad+=("repomd.xml of $fam/$arch is not signed by pg_sift.asc")
			for pg in $pgs; do
				f=$(find "$rpm/$fam/$arch" -name "pg_sift_$pg-${VERSION:-*}-*.rpm" | sort -V | tail -n 1)
				[[ -n $f ]] || { bad+=("no pg_sift_$pg ${VERSION:-} rpm for $fam/$arch"); continue; }
				rpmkeys --dbpath "$tmp/db" -K "$f" 2>&1 | grep 'signatures OK\|OK$' >/dev/null || bad+=("$(basename "$f") is not signed by pg_sift.asc")
			done
		done
		need "$rpm/pg_sift-$fam.repo"
	done
	rm -rf "$tmp"
}

verify_page() { # SITE: the page names the key that signs the tree and links every package in it
	local f fpr g
	need "$1/.nojekyll"
	[[ -f $1/index.html ]] || { bad+=("missing $1/index.html"); return; }
	g=$(mktemp -d) && fpr=$(GNUPGHOME=$g key_fpr "$1/pg_sift.asc") && rm -rf "$g"
	[[ -n $fpr ]] && grep -q "<code id=\"fingerprint\">$fpr</code>" "$1/index.html" || bad+=("index.html does not show the fingerprint of pg_sift.asc (${fpr:-none})")
	! grep -q '@[A-Z_]*@' "$1/index.html" || bad+=("index.html has a placeholder left: $(grep -o '@[A-Z_]*@' "$1/index.html" | sort -u | tr '\n' ' ')")
	for f in pg_sift.asc apt/pg_sift.gpg rpm/pg_sift-el.repo rpm/pg_sift-amzn2023.repo; do grep -qF "$f" "$1/index.html" || bad+=("index.html does not name $f"); done
	while IFS= read -r f; do grep -qF "href=\"$f\"" "$1/index.html" || bad+=("index.html does not link $f"); done < <(cd "$1" && find apt rpm -name '*.deb' -o -name '*.rpm' | sort)
}

verify() { # SITE
	local bad=()
	need "$1/pg_sift.asc"
	verify_apt "$1"
	verify_rpm "$1"
	verify_page "$1"
	((${#bad[@]} == 0)) || { printf 'build-apt-dnf-repo: %s\n' "${bad[@]}" >&2; return 1; }
	echo "verify: $1 has PostgreSQL ${PGS// /, }${VERSION:+ $VERSION} for ${ARCHES// /, } (rpm for Amazon Linux 2023: ${AMZN_PGS// /, }), signed, on index.html"
}

tree_hashes() { (cd "$1" && find . -type f -printf '%P\n' | sort | xargs -d '\n' sha256sum); } # SITE: every file, signatures too

selftest() {
	local t pg arch v=9.9.9 old=9.9.8
	SCRATCH=$(mktemp -d /tmp/sift-cbpkg-repo.XXXXXX); t=$SCRATCH; trap 'rm -rf "$SCRATCH"' EXIT
	export GNUPGHOME=$t/gnupg; mkdir -m 700 "$GNUPGHOME"
	gpg --batch --quiet --passphrase '' --quick-generate-key 'pg_sift selftest <selftest@example.com>' rsa3072 sign never 2>/dev/null
	GPG_KEY_ID=$(gpg --batch --list-keys --with-colons | awk -F: '/^fpr/ {print $10; exit}'); export GPG_KEY_ID
	export SOURCE_DATE_EPOCH=1700000000 BASE_URL=https://example.com/pg_sift GH_REPO=example/pg_sift GPG_PASSPHRASE=; SDE=$SOURCE_DATE_EPOCH
	mkdir -p "$t/pkgs"
	for pg in $PGS; do
		for arch in $ARCHES; do
			selftest_deb "$t" "$pg" "$arch" "$v"
			selftest_rpm "$t" "$pg" "$arch" el9 "$v"
			[[ " $AMZN_PGS " != *" $pg "* ]] || selftest_rpm "$t" "$pg" "$arch" amzn2023 "$v"
		done
	done
	selftest_deb "$t" 17 x86_64 "$old"; selftest_rpm "$t" 17 x86_64 el8 "$old"   # an older release: its deb stays, an rpm of another family is left out
	build "$t/pkgs" "$t/site" | tee "$t/build.out"
	grep -q "left out pg_sift_17-$old-1.el8.x86_64.rpm" "$t/build.out" || die "the el8 rpm of an older release was not left out with a note"
	verify "$t/site"
	VERSION=$v verify "$t/site" >/dev/null || die "the packages of $v failed verify VERSION=$v"
	! VERSION=9.9.10 verify "$t/site" >/dev/null 2>&1 || die "verify VERSION=9.9.10 passed without its packages"
	grep -q "href=\"apt/$POOL/postgresql-17-pg-sift_${old}-1_amd64.deb\"" "$t/site/index.html" || die "index.html does not list the deb of the older release"
	grep -q "<code id=\"fingerprint\">$GPG_KEY_ID</code>" "$t/site/index.html" || die "index.html does not show the key fingerprint"
	grep -q "Updated 2023-11-14 22:13 UTC" "$t/site/index.html" || die "index.html is not dated SOURCE_DATE_EPOCH"
	build "$t/pkgs" "$t/site2" >/dev/null 2>&1
	diff <(tree_hashes "$t/site") <(tree_hashes "$t/site2") >&2 || die "two builds of the same packages differ"
	[[ -z ${SELFTEST_KEEP:-} ]] || cp -a "$t/site" "$SELFTEST_KEEP"
	refused "a missing package" rm "$t/m/apt/$POOL/postgresql-18-pg-sift_$v-1_arm64.deb"
	refused "another fingerprint" sed -i 's/id="fingerprint">./id="fingerprint">X/' "$t/m/index.html"
	refused "a package missing from the page" sed -i "s|<a href=\"rpm/el/aarch64/pg_sift_19-$v-1.el9.aarch64.rpm\">|<a>|" "$t/m/index.html"
	refused "no .nojekyll" rm "$t/m/.nojekyll"
	refused "no index.html" rm "$t/m/index.html"
	echo "selftest: ok (signed apt and dnf repositories of $(wc -w <<<"$PGS") majors x $(wc -w <<<"$ARCHES") architectures and their page, reproducible, an older release's" \
		"packages kept and its other rpm family left out; a missing package, page, fingerprint, link or .nojekyll is refused)"
}

refused() { # WHAT CMD...: a copy of the selftest site ($t/site) changed by CMD in $t/m fails verify
	rm -rf "$t/m" && cp -a "$t/site" "$t/m" && "${@:2}"
	! verify "$t/m" >/dev/null 2>&1 || die "$1 passed verify"
}

selftest_deb() { # TMP PG ARCH VERSION: an empty package of that name
	local t=$1 name
	name=postgresql-$2-pg-sift_$4-1_$(deb_arch "$3")
	mkdir -p "$t/d/$name/DEBIAN"
	printf 'Package: postgresql-%s-pg-sift\nVersion: %s-1\nArchitecture: %s\nMaintainer: Example <maintainer@example.com>\nDescription: selftest\n' \
		"$2" "$4" "$(deb_arch "$3")" >"$t/d/$name/DEBIAN/control"
	dpkg-deb --build "$t/d/$name" "$t/pkgs/$name.deb" >/dev/null
}

selftest_rpm() { # TMP PG ARCH FAMILY VERSION: an empty signed-later package of that name
	local t=$1 pg=$2 arch=$3 fam=$4 v=$5 spec
	spec=$t/rpm-$pg-$fam-$arch.spec
	printf 'Name: pg_sift_%s\nVersion: %s\nRelease: 1.%s\nSummary: selftest\nLicense: PostgreSQL\n%%description\nselftest\n%%files\n' "$pg" "$v" "$fam" >"$spec"
	rpmbuild -bb --quiet --target "$arch-linux" --define "_topdir $t/rpmtop" --define "_rpmdir $t/pkgs" --define '_build_name_fmt %{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm' "$spec" >/dev/null ||
		die "rpmbuild failed for pg_sift_$pg $fam $arch"
}

case ${1:-} in
	build) [[ $# == 3 ]] || die "usage: build PKGDIR SITEDIR"; build "$2" "$3" ;;
	verify) [[ $# == 2 ]] || die "usage: verify SITEDIR"; verify "$2" ;;
	--selftest) selftest ;;
	*) sed -n '2,/^set /{/^#/p}' "$0" | sed 's/^# \?//'; exit 2 ;;
esac
