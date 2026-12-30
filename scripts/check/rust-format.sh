#!/usr/bin/env bash
# Every tracked Rust file has the layout rustfmt gives it with the rustfmt.toml of the tree. Fix: cargo fmt --all in rust/, or rustfmt FILE.
#
#   scripts/check/rust-format.sh             exit 1 and list the files that differ
#   scripts/check/rust-format.sh --selftest
set -euo pipefail
cd "$(dirname "$0")/../.."
command -v rustfmt >/dev/null || { echo "check-rust-format: rustfmt is missing: install it with the Rust toolchain (rustup component add rustfmt)" >&2; exit 1; }

unformatted() { xargs -0 -P "${LINT_JOBS:-8}" -n 60 rustfmt --config-path rustfmt.toml --check -l | sort -u; }   # NUL-separated files on standard input

if [[ ${1:-} == --selftest ]]; then
	d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
	printf 'pub fn add(first_operand: u64, second_operand: u64, third_operand: u64, fourth_operand: u64) -> u64 {\n    first_operand + second_operand\n}\n' >"$d/good.rs"
	printf 'pub fn add(\n    first: u64,\n    second: u64,\n) -> u64 {\n    first + second\n}\n' >"$d/bad.rs"
	got=$(printf '%s\0' "$d/good.rs" "$d/bad.rs" | unformatted || true)
	[[ $got == "$d/bad.rs" ]] || { echo "check-rust-format: selftest: want only bad.rs, got: $got"; exit 1; }
	echo "check-rust-format: selftest ok"
	exit 0
fi

files=$(git ls-files -z '*.rs' | unformatted) || { [[ -n $files ]] || exit 1; }
[[ -z $files ]] || { echo "$files"; echo "check-rust-format: format these files with cargo fmt --all in rust/ (rustfmt.toml sets the layout)"; exit 1; }
echo "check-rust-format: ok"
