#!/bin/bash
# try.sh IMAGE: machines of older systems, and one without glibc, take `runix` from the
# server of the image of RUNIX in one command, become its agents and run a job each.
# NETWORK=host has them on the network of this machine.
set -euo pipefail
image=$1
systems=(alpine/git:latest buildpack-deps:bullseye-scm buildpack-deps:focal-scm)

export RUNIX_TOKEN="systems-$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')"
work=$(mktemp -d)
net="runix-systems-$$"
network=${NETWORK:-$net}
at=http://ci:7878
[ "$network" = "$net" ] || at=http://127.0.0.1:7878
started=()
finish() {
  for name in "${started[@]}"; do docker rm --force "$name" > /dev/null || true; done
  docker images --quiet "$net" | xargs --no-run-if-empty docker rmi --force > /dev/null || true
  [ "$network" != "$net" ] || docker network rm "$net" > /dev/null || true
  rm -rf "$work"
}
trap finish EXIT
[ "$network" != "$net" ] || docker network create "$net" > /dev/null

# A repository the containers clone, whoever they run as.
mkdir -p "$work/app/.runix"
workflow="$work/app/.runix/pipeline.yml"
echo "jobs:" > "$workflow"
for system in "${systems[@]}"; do
  tag=$(echo "$system" | tr -c 'a-z0-9\n' '-')
  cat >> "$workflow" <<YAML
  $tag:
    runner: { os: linux, labels: [$tag] }
    timeout: 2m
    toolchains: { go: "1.27" }
    steps:
      - checkout
      - run: . /etc/os-release && echo "on \$PRETTY_NAME" && go run .
YAML
done
printf 'module hello\n\ngo 1.27\n' > "$work/app/go.mod"
printf 'package main\n\nfunc main() { println("built here") }\n' > "$work/app/main.go"
git -C "$work/app" init --quiet
git -C "$work/app" add .
git -C "$work/app" -c user.name=RUNIX -c user.email=runix@localhost commit --quiet --message systems
# It is of the user of this machine. In a file: Git reads it whatever its age.
printf '[safe]\n\tdirectory = *\n' > "$work/gitconfig"
chmod -R a+rX "$work"

common=(--network "$network" --env RUNIX_TOKEN --volume "$work/app:/app:ro"
  --volume "$work/gitconfig:/etc/gitconfig:ro")
# What reaches the internet from here goes to the containers too.
for name in HTTPS_PROXY NO_PROXY; do
  [ -z "${!name:-}" ] || common+=(--env "$name")
done
[ -z "${SSL_CERT_FILE:-}" ] || common+=(--volume "$SSL_CERT_FILE:/ca.pem:ro" --env SSL_CERT_FILE=/ca.pem)

started+=("$net-server")
alias=()
[ "$network" != "$net" ] || alias=(--network-alias ci)
docker run --detach --name "$net-server" "${alias[@]}" "${common[@]}" "$image" > /dev/null
for _ in $(seq 60); do
  docker exec "$net-server" runix server status --server http://127.0.0.1:7878 > /dev/null 2>&1 && break
  sleep 1
done

for system in "${systems[@]}"; do
  tag=$(echo "$system" | tr -c 'a-z0-9\n' '-')
  started+=("$net-$tag")
  docker run --detach --name "$net-$tag" --entrypoint sh "${common[@]}" "$system" -c "
    get() { if command -v curl > /dev/null; then curl -fsSL \"\$1\"; else wget -qO- \"\$1\"; fi; }
    get $at/install | RUNIX_TOKEN= RUNIX_INSTALL_DIR=/usr/local/bin sh" > /dev/null
  code=$(docker wait "$net-$tag")
  docker logs "$net-$tag"
  [ "$code" = 0 ] || { echo "$system: runix is not installed there"; exit 1; }
  docker commit "$net-$tag" "$net:$tag" > /dev/null
  started+=("$net-$tag-agent")
  docker run --detach --name "$net-$tag-agent" --entrypoint /usr/local/bin/runix "${common[@]}" \
    "$net:$tag" agent run --server "$at" --name "$tag" --tags "$tag" --work /work > /dev/null
done

if ! docker run --rm "${common[@]}" --workdir /app "$image" \
  pipeline submit --server "$at" --repository /app --wait; then
  for name in "${started[@]}"; do echo "== $name"; docker logs "$name" 2>&1 | tail -30; done
  exit 1
fi
