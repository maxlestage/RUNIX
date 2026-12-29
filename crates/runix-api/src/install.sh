#!/bin/sh
# Puts on this machine the `runix` command of the server it comes from. With RUNIX_TOKEN
# (better: the code of an invitation of the role `runner`), the machine becomes an agent of
# that server; what is after `sh -s --` goes to `runix agent install`.
#
#   curl -fsSL SERVER/install | sh
#   curl -fsSL SERVER/install | RUNIX_TOKEN=rnxi_… sh -s -- --capacity 2
#
# RUNIX_INSTALL_DIR: where the command goes (/usr/local/bin for root, else ~/.local/bin).
# RUNIX_TLS_CA: the authority of the server, when it is not a public one.
set -eu

say() { printf '%s\n' "$*" >&2; }
fail() { say "✗ $*"; exit 1; }

# Everything is in a function called on the last line: a script cut on its way does nothing.
main() {
    server='@SERVER@'
    case "$(uname -s)" in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) fail "this script is for Linux and macOS, not $(uname -s)" ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        arm64 | aarch64) arch=aarch64 ;;
        *) arch=$(uname -m) ;;
    esac
    # A shell under Rosetta says x86_64 on an Apple processor.
    if [ "$os" = macos ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
        arch=aarch64
    fi
    sum=
    case "$os-$arch" in
@SUMS@
    esac
    if [ -z "$sum" ]; then
        fail "this server has no runix for $os-$arch (it has: @HAS@): put one there, as docs/operations.md says, or build it: cargo build --release -p runix-cli"
    fi

    if [ -n "${RUNIX_INSTALL_DIR:-}" ]; then
        dir=$RUNIX_INSTALL_DIR
    elif [ "$(id -u)" = 0 ]; then
        dir=/usr/local/bin
    else
        dir=$HOME/.local/bin
    fi
    mkdir -p "$dir"
    dir=$(cd "$dir" && pwd)
    new=$dir/.runix.$$
    trap 'rm -f "$new"' EXIT
    trap 'exit 1' HUP INT TERM

    from="$server/install/runix-$os-$arch"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL ${RUNIX_TLS_CA:+--cacert "$RUNIX_TLS_CA"} -o "$new" "$from" || fail "$from was not fetched"
    elif command -v wget >/dev/null 2>&1; then
        wget -q ${RUNIX_TLS_CA:+--ca-certificate="$RUNIX_TLS_CA"} -O "$new" "$from" || fail "$from was not fetched"
    else
        fail "curl or wget is needed"
    fi
    if command -v sha256sum >/dev/null 2>&1; then
        got=$(sha256sum "$new")
    else
        got=$(shasum -a 256 "$new")
    fi
    got=${got%% *}
    # sha256sum puts a \ first when the name of the file has something to escape.
    [ "${got#\\}" = "$sum" ] || fail "$from is not the one the server announced (SHA-256 $got, not $sum)"

    chmod 755 "$new"
    version=$("$new" --version) || fail "the runix of this server does not run on this machine (an older system, or Alpine?): put one that runs on any Linux there, as docs/operations.md says, or build it here: cargo build --release -p runix-cli"
    mv -f "$new" "$dir/runix"
    say "✓ $version is $dir/runix"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) say "  $dir is not in the PATH: export PATH=\"$dir:\$PATH\"" ;;
    esac

    if [ -z "${RUNIX_TOKEN:-}" ] && [ $# -eq 0 ]; then
        say "  to make this machine an agent: RUNIX_TOKEN=… $dir/runix agent install --server $server --start"
        return
    fi
    # Root has no session of its own for a service to run in.
    if [ "$os" = linux ] && [ "$(id -u)" = 0 ]; then
        system=--system
        for arg in "$@"; do
            [ "$arg" != --system ] || system=
        done
        set -- ${system:+"$system"} "$@"
    fi
    "$dir/runix" agent install --server "$server" --start "$@" </dev/null
}

main "$@"
