# shellcheck shell=bash
# Sourced by scripts/run/{coldiff,coverage,plangate,corpus}.sh: storage-format resolution and database/session helpers (--format).
#   f2       Format 2.0 (the default of the release library); the testing build says sift.test_create_format1 = off
#   f1       Format 1 (the testing build only: sift.test_create_format1 = on)
#   release  the release build, which defines no test setting: none is read or set
# Precedence: explicit --format flag -> SIFT_TEST_FORMAT -> numeric SIFT_FORMAT (1 -> f1, 2 -> f2) -> f2.
# Callers that use database scope define sql (psql in the database that has pg_sift) and call format_apply FORMAT.

format_valid() { [[ ${1:-} == f2 || ${1:-} == f1 || ${1:-} == release ]]; }

format_default() {
	if [[ -n ${SIFT_TEST_FORMAT:-} ]]; then
		echo "$SIFT_TEST_FORMAT"
	elif [[ ${SIFT_FORMAT:-} == 1 ]]; then
		echo f1
	else
		echo f2
	fi
}

format_num() {
	case ${1:-} in
		f1) echo 1 ;;
		f2|release) echo 2 ;;
		*) echo "format: unknown format '${1:-}' (f2, f1 or release)" >&2; return 1 ;;
	esac
}

format_pgoptions() {
	case ${1:-} in
		f2) echo '-c sift.test_create_format1=off' ;;
		f1) echo '-c sift.test_create_format1=on' ;;
		release) ;;
		*) echo "format: unknown format '${1:-}' (f2, f1 or release)" >&2; return 1 ;;
	esac
}

format_pin_file() { [[ ${1:-} == f1 ]] && echo "$3" || echo "$2"; }

# format_check_flavor FMT TESTING [strict]: TESTING is 't' (testing build) or 'f' (release build).
# In strict mode (plangate, corpus), --format f2 is refused on a release library so the caller passes --format release.
format_check_flavor() {
	local fmt=$1 testing=$2 mode=${3:-permissive}
	case $fmt:$testing in
		release:f) return 0 ;;
		f2:f)
			[[ $mode != strict ]] && return 0
			echo "--format f2 needs the testing build (scripts/pgtest.sh install): this cluster has the release library (use --format release)" >&2
			return 1 ;;
		release:t)
			echo "--format release needs the release build (SIFT_TESTING= scripts/pgtest.sh install): this library defines the test settings" >&2
			return 1 ;;
		f1:f)
			echo "--format f1 needs the testing build (scripts/pgtest.sh install): the release library creates Format 2.0 only" >&2
			return 1 ;;
	esac
}

format_apply() {
	local fmt=$1 testing
	testing=$(sql -c "LOAD 'pg_sift'" -c "SELECT count(*) = 1 FROM pg_settings WHERE name = 'sift.test_create_format1'" | tail -1)
	format_check_flavor "$fmt" "$testing" || exit 1
	[[ $testing == t ]] || return 0
	sql -c "DO \$\$ BEGIN EXECUTE format('ALTER DATABASE %I SET sift.test_create_format1 = %s', current_database(), '$([[ $fmt == f1 ]] && echo on || echo off)'); END \$\$"
}
