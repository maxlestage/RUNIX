#!/bin/bash
# toolchains.sh IMAGE: each toolchain RUNIX installs builds and runs a program there, with
# what the image has of the system and nothing else.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/.runix" "$work/go"
cat > "$work/.runix/pipeline.yml" <<'YAML'
defaults: { timeout: 15m }
jobs:
  node:
    runner: linux
    toolchains: { node: lts }
    steps: [checkout, { run: node hello.js }]
  go:
    runner: linux
    toolchains: { go: latest }
    steps: [checkout, { run: cd go && go run . }]
  rust:
    runner: linux
    toolchains: { rust: stable }
    steps: [checkout, { run: rustc hello.rs && ./hello }]
  python:
    runner: linux
    toolchains: { python: latest }
    steps: [checkout, { run: python3 hello.py }]
  java:
    runner: linux
    toolchains: { java: lts }
    steps: [checkout, { run: java Hello.java }]
  dotnet:
    runner: linux
    toolchains: { dotnet: lts }
    steps: [{ run: dotnet new console --output hello && dotnet run --project hello }]
  bun:
    runner: linux
    toolchains: { bun: latest }
    steps: [checkout, { run: bun hello.js }]
  deno:
    runner: linux
    toolchains: { deno: latest }
    steps: [checkout, { run: deno run hello.js }]
  dart:
    runner: linux
    toolchains: { dart: stable }
    steps: [checkout, { run: dart run hello.dart }]
  swift:
    runner: linux
    toolchains: { swift: latest }
    steps: [checkout, { run: swiftc hello.swift && ./hello }]
  rythme:
    runner: linux
    toolchains: { rythme: latest }
    steps: [{ run: rythme --version }]
YAML
echo 'console.log("Hello");' > "$work/hello.js"
printf 'module hello\n' > "$work/go/go.mod"
printf 'package main\n\nimport "net/http"\n\nfunc main() { println(http.StatusOK) }\n' > "$work/go/main.go"
echo 'fn main() { println!("Hello"); }' > "$work/hello.rs"
echo 'import ssl, sqlite3; print("Hello")' > "$work/hello.py"
echo 'class Hello { public static void main(String[] a) { System.out.println("Hello"); } }' > "$work/Hello.java"
printf 'import Foundation\n\nprint("Hello", Date())\n' > "$work/hello.swift"
echo 'void main() { print("Hello"); }' > "$work/hello.dart"
chmod -R a+rX "$work"
more=()
[ -z "${HTTPS_PROXY:-}" ] || more+=(--env HTTPS_PROXY)
[ -z "${SSL_CERT_FILE:-}" ] || more+=(--volume "$SSL_CERT_FILE:/ca.pem:ro" --env SSL_CERT_FILE=/ca.pem)
[ -z "${NETWORK:-}" ] || more+=(--network "$NETWORK")
docker run --rm "${more[@]}" --volume "$work:/project:ro" --entrypoint sh "$1" -c \
  'cp -r /project /tmp/project && cd /tmp/project && runix pipeline run'
