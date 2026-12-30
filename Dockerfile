# syntax=docker/dockerfile:1
# The image of RUNIX: the `runix` command alone, its server by default, run as a user
# of its own; its folder is a volume.
#
#   docker build -t runix .
#
# From a `runix` built already (the binary, named `runix`, alone in the context):
#
#   docker build --build-arg BINARY=prebuilt -f Dockerfile -t runix DIR
#
# For agents whose jobs compile, the same with a C compiler, which Rust links with:
#
#   docker build --target agent -t runix-agent .
ARG BINARY=source

FROM rust:1-trixie AS source
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p runix-cli \
 && install -D target/release/runix /out/usr/local/bin/runix
# The one this server gives to the machines that join it runs on every Linux, older than
# this one or without its C library (Alpine).
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools cmake \
 && target="$(uname -m)-unknown-linux-musl" && rustup target add "$target" \
 && cargo build --release --locked -p runix-cli --target "$target" \
 && install -D "target/$target/release/runix" \
      "/out/usr/local/share/runix/programs/runix-linux-$(uname -m)"

FROM scratch AS prebuilt
COPY runix /out/usr/local/bin/runix

FROM ${BINARY} AS binary

FROM debian:trixie-slim AS runix
# Git: an agent clones the sources of its jobs; the certificates: HTTPS; what the toolchains
# RUNIX installs need of the system: libatomic for Node.js, ICU for .NET; and, for the agent,
# what Swift does.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git libatomic1 libicu76 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --user-group --home-dir /var/lib/runix --create-home runix
COPY --from=binary /out/ /
ENV RUNIX_PROGRAMS=/usr/local/share/runix/programs
USER runix
WORKDIR /var/lib/runix
VOLUME /var/lib/runix
EXPOSE 7878
ENTRYPOINT ["runix"]
CMD ["server", "--listen", "0.0.0.0:7878", "--data", "/var/lib/runix"]

FROM runix AS agent
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      g++ make pkg-config libxml2 libncurses6 libsqlite3-0 libcurl4 \
 && rm -rf /var/lib/apt/lists/*
USER runix

# The one built when no target is named.
FROM runix
