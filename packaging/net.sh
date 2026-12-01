# shellcheck shell=bash
# Sourced by the container scripts (mounted at /net.sh): a stalled mirror connection fails after 20 s and is retried, instead of
# hanging for many minutes (the dnf and apt runs of the release jobs sat silent for 13 to 24 minutes). Needs FMT (deb or rpm).
if [[ $FMT == deb ]]; then
	printf 'Acquire::Retries "5";\nAcquire::http::Timeout "20";\nAcquire::https::Timeout "20";\nAcquire::ForceIPv4 "true";\n' > /etc/apt/apt.conf.d/99net
	rm -f /etc/apt/apt.conf.d/docker-clean /var/lib/man-db/auto-update
	mkdir -p /var/cache/apt/archives/partial
else
	printf 'timeout=20\nretries=5\nip_resolve=4\n' >> /etc/dnf/dnf.conf
fi

apt_install() {
	local -x DEBIAN_FRONTEND=noninteractive
	local attempt delay=2 rc=0 source mirror pat current="" extra_current="" updated=0 dl_ok=0
	local mirrors=("" "" "")
	local apt_opts=(
		-o Dpkg::Options::=--force-confdef
		-o Dpkg::Options::=--force-confold
		-o Dpkg::Options::=--force-unsafe-io
		-o Acquire::ForceIPv4=true
		-o Acquire::Retries=5
		-o Acquire::http::Timeout=20
		-o Acquire::https::Timeout=20
	)
	rm -f /etc/apt/apt.conf.d/docker-clean /var/lib/man-db/auto-update
	mkdir -p /var/cache/apt/archives/partial

	case ${ID:-} in
		ubuntu)
			case $(dpkg --print-architecture) in
				amd64) current=archive.ubuntu.com/ubuntu; extra_current=security.ubuntu.com/ubuntu; mirrors=("" azure.archive.ubuntu.com/ubuntu mirror.rackspace.com/ubuntu) ;;
				arm64) current=ports.ubuntu.com/ubuntu-ports; mirrors=("" mirrors.mit.edu/ubuntu-ports ports.ubuntu.com/ubuntu-ports) ;;
			esac
			;;
		debian)
			current=deb.debian.org/debian
			mirrors=("" ftp.us.debian.org/debian mirrors.kernel.org/debian)
			;;
	esac

	for attempt in 0 1 2; do
		mirror=${mirrors[attempt]}
		if [[ -n $mirror && -n $current && $mirror != "$current" ]]; then
			for source in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
				[[ -f $source ]] || continue
				for pat in "$current" "$extra_current"; do
					[[ -n $pat ]] || continue
					sed -Ei "s#(^|[[:space:]])(https?://)${pat//./\\.}([/[:space:]]|$)#\\1\\2$mirror\\3#g" "$source" || return
				done
			done
			current=$mirror
			extra_current=""
		fi
		if timeout -k 5 "${APT_UPDATE_TIMEOUT:-25}" apt-get update -qq -o APT::Update::Error-Mode=any "${apt_opts[@]}"; then
			updated=1
			if timeout -k 5 "${APT_DL_TIMEOUT:-25}" apt-get install -y -qq --download-only --no-install-recommends "${apt_opts[@]}" "$@"; then
				dl_ok=1
				break
			else
				rc=$?
			fi
		else
			rc=$?
		fi
		(( attempt < 2 )) || break
		echo "apt: attempt $((attempt + 1)) failed; retrying in ${delay}s" >&2
		sleep "$delay"
		delay=$((delay * 2))
	done

	if (( updated )); then
		if (( ! dl_ok )); then
			echo "apt: download step did not finish across 3 attempts (last status $rc); trying install from cache" >&2
		fi
		rc=0
		apt-get install -y -qq --no-install-recommends "${apt_opts[@]}" "$@" || rc=$?
	else
		echo "apt: update failed after 3 attempts" >&2
	fi
	rm -f /var/cache/apt/archives/lock
	if [[ -n ${HOST_UID:-} ]]; then
		chown -R "$HOST_UID" /var/cache/apt/archives 2>/dev/null || chmod -R a+rX /var/cache/apt/archives
	fi
	return "$rc"
}
