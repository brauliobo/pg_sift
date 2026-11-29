# shellcheck shell=bash
# Sourced by the container scripts (mounted at /net.sh): a stalled mirror connection fails after 20 s and is retried, instead of
# hanging for many minutes (the dnf and apt runs of the release jobs sat silent for 13 to 24 minutes). Needs FMT (deb or rpm).
if [[ $FMT == deb ]]; then
	printf 'Acquire::Retries "5";\nAcquire::http::Timeout "20";\nAcquire::https::Timeout "20";\n' > /etc/apt/apt.conf.d/99net
else
	printf 'timeout=20\nretries=5\nip_resolve=4\n' >> /etc/dnf/dnf.conf
fi

apt_install() {
	local -x DEBIAN_FRONTEND=noninteractive
	local attempt delay=2 rc source mirror current=archive.ubuntu.com/ubuntu
	local mirrors=("" "" "")
	if [[ $ID == ubuntu ]]; then
		case $(dpkg --print-architecture) in
			amd64) mirrors=("" azure.archive.ubuntu.com/ubuntu mirror.rackspace.com/ubuntu) ;;
			arm64) mirrors=("" ports.ubuntu.com/ubuntu-ports mirrors.mit.edu/ubuntu-ports) ;;
		esac
	fi

	for attempt in 0 1 2; do
		mirror=${mirrors[attempt]}
		if [[ -n $mirror ]]; then
			for source in /etc/apt/sources.list /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
				[[ -f $source ]] || continue
				sed -Ei "s#(^|[[:space:]])(https?://)${current//./\\.}([/[:space:]]|$)#\\1\\2$mirror\\3#g" "$source" || return
			done
			current=$mirror
		fi
		if apt-get update -qq -o APT::Update::Error-Mode=any && apt-get install -y -qq --no-install-recommends "$@"; then
			return 0
		else
			rc=$?
		fi
		(( attempt < 2 )) || break
		echo "apt: attempt $((attempt + 1)) failed; retrying in ${delay}s" >&2
		sleep "$delay"
		delay=$((delay * 2))
	done
	echo "apt: update/install failed after 3 attempts" >&2
	return "$rc"
}
