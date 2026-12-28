#!/usr/bin/env bash
#
# The GitHub Action (action.yml): downloads the tsuka release that this checkout belongs to and runs it.
set -euo pipefail

fail() {
    echo "::error::$*"
    exit 2
}

case "$INPUT_FAIL_ON_FINDINGS" in
    true | false) ;;
    *) fail "fail-on-findings must be true or false, got '$INPUT_FAIL_ON_FINDINGS'." ;;
esac

case "$RUNNER_OS-$RUNNER_ARCH" in
    Linux-X64) archive=tsuka-x86_64-unknown-linux-gnu.tar.gz ;;
    Linux-ARM64) archive=tsuka-aarch64-unknown-linux-gnu.tar.gz ;;
    macOS-X64) archive=tsuka-x86_64-apple-darwin.tar.gz ;;
    macOS-ARM64) archive=tsuka-aarch64-apple-darwin.tar.gz ;;
    Windows-X64) archive=tsuka-x86_64-pc-windows-msvc.zip ;;
    *) fail "tsuka has no binary for $RUNNER_OS $RUNNER_ARCH." ;;
esac

# The release workflow stamps the version, so a tag of this repository runs the release of that tag.
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$GITHUB_ACTION_PATH/Cargo.toml")
dir="$RUNNER_TEMP/tsuka-$version"
if [ ! -d "$dir" ]; then
    download=$(mktemp -d "$RUNNER_TEMP/tsuka.XXXXXX")
    # No `|| fail` after the subshell: it would turn `set -e` off inside, and with it the checksum.
    (
        cd "$download"
        for file in "$archive" SHA256SUMS.txt; do
            curl -fsSL --retry 3 -O "https://github.com/PfauLabs/tsuka/releases/download/v$version/$file"
        done
        # macOS may lack `sha256sum`, and Git Bash on Windows lacks `shasum`.
        sha256=$(command -v sha256sum || echo "shasum -a 256")
        grep " [ *]$archive\$" SHA256SUMS.txt | $sha256 -c -
        case "$archive" in
            # Git Bash has no `unzip`, but the tar of Windows reads zip files.
            *.zip) "$SYSTEMROOT/System32/tar.exe" -xf "$archive" ;;
            *) tar -xzf "$archive" ;;
        esac
    )
    mv "$download" "$dir"
fi

flags=(--color never)
[ -z "$INPUT_PROFILE" ] || flags+=(--profile "$INPUT_PROFILE")
[ -z "$INPUT_ONLY" ] || flags+=(--only "$INPUT_ONLY")
[ -z "$INPUT_IGNORE" ] || flags+=(--ignore "$INPUT_IGNORE")
[ -z "$INPUT_BASELINE" ] || flags+=(--baseline "$INPUT_BASELINE")
[ -z "$INPUT_SINCE" ] || flags+=(--since "$INPUT_SINCE")
check() {
    "$dir/tsuka" check "${flags[@]}" "$@" -- "$INPUT_PATH"
}

# tsuka reports paths relative to the project, GitHub wants them relative to the repository.
prefix=${INPUT_PATH#./}
prefix=${prefix%/}/
[ "$prefix" != ./ ] || prefix=

if [ -n "$INPUT_SARIF" ]; then
    mkdir -p "$(dirname "$INPUT_SARIF")"
    status=0
    report=$(check --format sarif) || status=$?
    [ "$status" -le 1 ] || exit "$status"
    PREFIX=${prefix// /%20} awk '
        /^ *"uri": "/ && !/"uri": "file:/ { i = index($0, ": \""); $0 = substr($0, 1, i + 2) ENVIRON["PREFIX"] substr($0, i + 3) }
        { print }
    ' <<<"$report" >"$INPUT_SARIF"
fi

status=0
report=$(check) || status=$?
printf '%s\n' "$report"
PREFIX=$prefix awk '
    function escape(text) { gsub(/%/, "%25", text); gsub(/\r/, "", text); return text }
    function property(text) { text = escape(text); gsub(/:/, "%3A", text); gsub(/,/, "%2C", text); return text }
    /^(error|warning)\[[a-z-]+\]: / {
        level = $0; sub(/\[.*/, "", level)
        rule = $0; sub(/^[a-z]+\[/, "", rule); sub(/\].*/, "", rule)
        message = $0; sub(/^[^ ]+ /, "", message)
        next
    }
    level && /^ *--> / {
        at = $0; sub(/^ *--> /, "", at)
        n = split(at, parts, ":")
        file = substr(at, 1, length(at) - length(parts[n - 1]) - length(parts[n]) - 2)
        printf "::%s file=%s,line=%s,col=%s,title=tsuka %s::%s\n", level, property(ENVIRON["PREFIX"] file),
            parts[n - 1], parts[n] + 0, rule, escape(message)
        level = ""
    }
' <<<"$report"

[ "$status" -ne 1 ] || [ "$INPUT_FAIL_ON_FINDINGS" = true ] || status=0
exit "$status"
