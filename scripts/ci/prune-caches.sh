#!/usr/bin/env bash
# scripts/ci/prune-caches.sh [--dry-run] [--prefix PREFIX] [--ref REF]: delete Actions cache entries superseded by a newer entry of the same family and ref.
# Without --prefix, groups every cache by (ref, key without trailing content-hash/date segments) and deletes all but the newest in each group.
# With --prefix, restricts to entries on REF (default $GITHUB_REF) whose key starts with PREFIX and keeps only the newest matching entry.
# Uses the GitHub REST API via python3 when GITHUB_REPOSITORY and GH_TOKEN are set (works inside CI containers without gh), falling back to gh locally.
set -euo pipefail

dry=0
prefix=
ref=
while (( $# )); do
	case $1 in
		--dry-run) dry=1 ;;
		--prefix) prefix=${2:?--prefix requires a value}; shift ;;
		--ref) ref=${2:?--ref requires a value}; shift ;;
		*) echo "usage: $0 [--dry-run] [--prefix PREFIX] [--ref REF]" >&2; exit 2 ;;
	esac
	shift
done
[[ -n $ref || -z $prefix ]] || ref=${GITHUB_REF:-}

if [[ -n ${GITHUB_REPOSITORY:-} && -n ${GH_TOKEN:-} ]]; then
	python3 -I - "$GITHUB_REPOSITORY" "$dry" "$prefix" "$ref" <<'PY'
import json, os, re, sys, urllib.error, urllib.parse, urllib.request

repo, dry_s, prefix, ref = sys.argv[1:5]
dry = dry_s == "1"
token = os.environ["GH_TOKEN"]
api = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/")
headers = {
    "Authorization": f"Bearer {token}",
    "Accept": "application/vnd.github+json",
    "X-GitHub-Api-Version": "2022-11-28",
    "User-Agent": "pg_sift-ci",
}

entries = []
page = 1
while True:
    q = {"per_page": "100", "page": str(page)}
    if prefix:
        q["key"] = prefix
    if ref:
        q["ref"] = ref
    url = f"{api}/repos/{repo}/actions/caches?{urllib.parse.urlencode(q)}"
    req = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        if e.code in (401, 403, 404):
            sys.exit(0)
        raise
    batch = data.get("actions_caches") or []
    entries.extend(batch)
    if len(batch) < 100 or page >= 10:
        break
    page += 1

suffix_re = re.compile(r"-([0-9a-f]{12,}|[0-9]{4}-[0-9]{2}-[0-9]{2})$")
groups = {}
for e in entries:
    key = e.get("key", "")
    eref = e.get("ref", "")
    if prefix and not key.startswith(prefix):
        continue
    if ref and eref != ref:
        continue
    fam = prefix if prefix else suffix_re.sub("", key)
    groups.setdefault((eref, fam), []).append(e)

for (eref, _fam), items in groups.items():
    items.sort(key=lambda x: x.get("created_at", ""))
    for e in items[:-1]:
        cid = e["id"]
        key = e.get("key", "")
        print(f"superseded: {eref} {key}")
        if dry:
            continue
        req = urllib.request.Request(
            f"{api}/repos/{repo}/actions/caches/{cid}",
            headers=headers,
            method="DELETE",
        )
        try:
            with urllib.request.urlopen(req, timeout=30):
                pass
        except urllib.error.HTTPError as err:
            if err.code not in (403, 404):
                raise
PY
	exit 0
fi

gh cache list --limit 1000 --json id,key,ref,createdAt |
	jq -r --arg prefix "$prefix" --arg ref "$ref" '
		map(select(($prefix == "" or (.key | startswith($prefix))) and ($ref == "" or .ref == $ref)))
		| group_by([.ref, (if $prefix != "" then $prefix else (.key | sub("-([0-9a-f]{12,}|[0-9]{4}-[0-9]{2}-[0-9]{2})$"; "")) end)])[]
		| sort_by(.createdAt)[:-1][] | [.id, .ref, .key] | @tsv' |
	while IFS=$'\t' read -r id cref key; do
		echo "superseded: $cref $key"
		(( dry )) || gh cache delete "$id"
	done
