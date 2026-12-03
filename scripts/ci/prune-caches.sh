#!/usr/bin/env bash
# scripts/ci/prune-caches.sh [--dry-run]: delete the Actions cache entries that a newer entry of the same family and ref supersedes. A family is the key without its
# trailing content hash or day (ccache-pg18-...-testing-18.7-<sha256>, apt-pg18-...-<date>). Every commit saves a new ccache generation of about 5 GB; past the 10 GB
# limit of the repository GitHub evicts the least recently used entries, and the released libraries of old-lib.sh are among them: a shard that misses them builds
# every release again and its compat jobs outlast CI_JOB_TIMEOUT. Run by the `caches` job of ci.yml once the builds have saved theirs (needs actions: write, GH_TOKEN)
set -euo pipefail
dry=${1:-}
gh cache list --limit 1000 --json id,key,ref,createdAt --jq '
	group_by([.ref, (.key | sub("-([0-9a-f]{12,}|[0-9]{4}-[0-9]{2}-[0-9]{2})$"; ""))])[]
	| sort_by(.createdAt)[:-1][] | [.id, .ref, .key] | @tsv' |
	while IFS=$'\t' read -r id ref key; do
		echo "superseded: $ref $key"
		[[ $dry == --dry-run ]] || gh cache delete "$id"
	done
