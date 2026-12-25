# The CI image of one PostgreSQL major (scripts/ci/image.sh, .github/workflows/ci-images.yml): the server and its development files from PGDG with
# scripts/build/pgdg-repo.sh and scripts/build/apt-install.sh, the previous major for pg_upgrade, and every tool of the build and test shards of
# ci-pg-build.yml and ci-pg-test.yml, so a shard installs nothing. Built from scripts/build (the context is only the two scripts):
#   docker build -f scripts/ci/Dockerfile --build-arg PG_MAJOR=18 scripts/build
# The user is runner, UID 1001 like the user of a hosted runner, so the workspace the runner mounts is its own, and PostgreSQL, which refuses root, starts.
FROM ubuntu:24.04
ARG PG_MAJOR=18
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
COPY pgdg-repo.sh apt-install.sh /tmp/apt/
RUN apt-get update \
 && apt-get install -y --no-install-recommends sudo curl ca-certificates \
 && /tmp/apt/pgdg-repo.sh \
 && extra=() \
 && if [ "$PG_MAJOR" -gt 17 ]; then extra+=("postgresql-$((PG_MAJOR - 1))" "postgresql-server-dev-$((PG_MAJOR - 1))"); fi \
 && if [ "$PG_MAJOR" = 18 ]; then extra+=(postgresql-18-squeeze postgresql-18-repack); fi \
 && /tmp/apt/apt-install.sh "postgresql-$PG_MAJOR" "postgresql-server-dev-$PG_MAJOR" "${extra[@]}" \
      build-essential pkgconf ccache lld git python3 perl libipc-run-perl liblz4-dev libzstd-dev libicu-dev \
      zstd lz4 xz-utils jq bc gdb patch file procps psmisc locales bsdextrautils clang python3-clang libclang-rt-dev \
      rustc-1.97 cargo-1.97 rust-1.97-clippy rustfmt-1.97 \
 && sed -i 's/^# *\(en_US.UTF-8\)/\1/' /etc/locale.gen && locale-gen \
 && rm -rf /tmp/apt /var/lib/apt/lists/* /var/cache/apt/archives/*.deb \
 && useradd -m -u 1001 -U runner \
 && echo 'runner ALL=(ALL) NOPASSWD:ALL' >/etc/sudoers.d/runner \
 && chmod 0440 /etc/sudoers.d/runner
ENV LANG=C.UTF-8 PATH=/usr/lib/rust-1.97/bin:/usr/lib/postgresql/${PG_MAJOR}/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
USER runner
