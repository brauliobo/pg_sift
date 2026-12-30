#!/usr/bin/env bash
# Writes test/fixtures/parts: one relation per kind of Format 2 part, made by the extension of this checkout, for the Rust tests that read parts without PostgreSQL.
#
#   SIFT_TMP=/tmp/sift-fixture SIFT_PORT=56280 scripts/pgtest.sh install && scripts/pgtest.sh start && scripts/compat/part-fixtures.sh
#
# Run it only to change the fixtures; the files are committed. NAME is the kind of part:
#   NAME.pages     the pages of its parts: block number (4 bytes, little endian) and page (8192 bytes), ascending
#   NAME.sections  one line per section as the extension reads it: part_gen part_id header_blk tag flags stored_len len crc32c, the last two of the decompressed bytes
#   NAME.frames    the ZSTD frames in those pages: crc32c and length of the frame, length of what it holds (4 bytes each), and what it holds
#   NAME.rows      the rows of the table, tab separated, in the order of the key
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${SIFT_FIXTURE_OUT:-$REPO/test/fixtures/parts}
eval "$("$REPO/scripts/pgtest.sh" env)"
DB=part_fixtures
sql() { psql -X -q -A -t -F $'\t' -v ON_ERROR_STOP=1 -d "$DB" "$@"; }

psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB" -c "CREATE DATABASE $DB"
trap 'psql -X -q -d postgres -c "DROP DATABASE IF EXISTS $DB"' EXIT
sql -o /dev/null -f "$REPO/scripts/compat/part-fixtures.sql"
sql -c CHECKPOINT

mkdir -p "$OUT"
data=$(sql -c 'SHOW data_directory')
sql -c "SELECT name, rel::regclass, pg_relation_filepath(rel::regclass), coalesce(rows, '') FROM fixture ORDER BY name" |
	while IFS=$'\t' read -r name rel path rows; do
		sql -c "SELECT part_gen, part_id, header_blk, tag, flags, stored_len, length(data), crc32c(data) FROM extension_sections('$rel') ORDER BY 1, 4" </dev/null >"$OUT/$name.sections"
		python3 "$REPO/scripts/compat/part-pages.py" "$data/$path" "$OUT/$name"
		rm -f "$OUT/$name.rows"
		[[ -z $rows ]] || sql -c "$rows" </dev/null >"$OUT/$name.rows"
	done
ls -l "$OUT"
