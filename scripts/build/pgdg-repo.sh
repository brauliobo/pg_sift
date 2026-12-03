#!/usr/bin/env bash
# The PGDG apt repository on a hosted runner (the workflows install the server and its development files from it), without a default cluster:
# the tests start their own, so no service listens on 5432. Every call is bounded (scripts/build/apt-install.sh).
set -euo pipefail
. "$(dirname "$0")/apt-install.sh"
sudo install -d /usr/share/postgresql-common/pgdg
apt_bounded $((APT_UNIT * 3)) curl -fsSL --max-time 25 --retry 5 --retry-all-errors --retry-delay 2 -o /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc https://www.postgresql.org/media/keys/ACCC4CF8.asc
. /etc/os-release
echo "deb [signed-by=/usr/share/postgresql-common/pgdg/apt.postgresql.org.asc] https://apt.postgresql.org/pub/repos/apt ${VERSION_CODENAME}-pgdg main" |
	sudo tee /etc/apt/sources.list.d/pgdg.list
# Scope apt-get update to pgdg.list only when apt already resolves Ubuntu universe packages from its active pre-baked lists:
# refreshing all Ubuntu/Microsoft/third-party repos downloads ~15 MB (11-17 s) on every job. Checking /var/lib/apt/lists/*_Packages*
# alone is insufficient because third-party or mirror-mismatched lists pass the glob while universe packages still lack a candidate;
# apt-cache madison queries apt's own active source indexes and ignores dpkg status. Fall back to a full update when absent.
if [[ -n $(apt-cache madison libipc-run-perl 2>/dev/null || true) ]]; then
	apt_get 3 $((APT_UNIT * 2)) update \
		-o Dir::Etc::sourcelist=/etc/apt/sources.list.d/pgdg.list \
		-o Dir::Etc::sourceparts=- \
		-o APT::Get::List-Cleanup=0
else
	apt_get 3 $((APT_UNIT * 2)) update
fi
# the x86 image ships postgresql-common (its PostgreSQL 16): the setting is written into its file, which the upgrade the server packages pull keeps (--force-confold), and no install of its own is needed
[[ -e /etc/postgresql-common/createcluster.conf ]] || apt_install postgresql-common || { apt_get 3 $((APT_UNIT * 2)) update; apt_install postgresql-common; }
sudo sed -i 's/^#\?create_main_cluster.*/create_main_cluster = false/' /etc/postgresql-common/createcluster.conf
