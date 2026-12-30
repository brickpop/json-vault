#!/bin/sh
# Record access settings and every listed repository in a stopped lsond state.
set -eu
state=$1
server=${2:-lsond}
git --git-dir="$state/control.git" fsck --full >&2
entries=$("$server" list "$state")
printf '%s\n' "$entries"
printf '%s\n' "$entries" | while read -r kind name format; do
    [ "$kind" = vault ] || continue
    case "$name" in ''|*[!a-z0-9_-]*) echo "Invalid vault name" >&2; exit 1 ;; esac
    repo="$state/repos/$name.git"
    [ -d "$repo" ] || { echo "Missing $repo" >&2; exit 1; }
    actual=$(git --git-dir="$repo" rev-parse --show-object-format)
    [ "$actual" = "$format" ] || { echo "Wrong format in $repo" >&2; exit 1; }
    git --git-dir="$repo" fsck --full >&2
    head=$(git --git-dir="$repo" for-each-ref --format='%(objectname)' refs/heads/main)
    printf 'vault %s %s %s\n' "$name" "$actual" "${head:-empty}"
done
