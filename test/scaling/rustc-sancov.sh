#!/usr/bin/env bash
# RUSTC_WORKSPACE_WRAPPER of the scaling gate: the workspace crates, never their dependencies or build scripts, are compiled with the hooks op_counters.c counts.
for arg in "$@"; do
	case "$arg" in
		build_script_*|proc-macro) exec "$@" ;;
	esac
done
read -ra flags <<<"$RUSTC_SANCOV"
exec "$@" "${flags[@]}"
