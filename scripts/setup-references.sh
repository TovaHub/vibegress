#!/bin/sh
# Recreate the pinned upstream sources beside the Vibegress checkout.
set -eu

parent=$(CDPATH= cd -P "$(dirname "$0")/../.." && pwd)
refs="$parent/vibegress-references"
mkdir -p "$refs"

fail() {
    printf 'Error: %s\n' "$1" >&2
    exit 1
}

checkout() {
    repo=$1 tag=$2 commit=$3
    dir="$refs/${repo##*/}"
    history=$4

    if [ ! -e "$dir" ] && [ ! -L "$dir" ]; then
        if [ "$tag" = untagged ]; then
            set -- --no-checkout
        else
            set -- --branch "$tag"
        fi
        if [ "$history" = shallow ]; then
            set -- "$@" --depth=1
        fi
        git -c advice.detachedHead=false clone "$@" "https://github.com/$repo.git" "$dir"
        if [ "$tag" = untagged ]; then
            git -C "$dir" checkout --detach "$commit"
        fi
    fi

    [ -e "$dir/.git" ] || fail "$dir is not a Git checkout. Inspect it before retrying."
    head=$(git -C "$dir" rev-parse HEAD)
    [ "$head" = "$commit" ] || fail "$dir is at $head. Expected $tag ($commit)."
    changes=$(git -C "$dir" status --porcelain --untracked-files=normal)
    [ -z "$changes" ] || fail "$dir has local changes. Inspect them before retrying."
    if [ "$history" = full ]; then
        shallow=$(git -C "$dir" rev-parse --is-shallow-repository)
        [ "$shallow" = false ] || fail "$dir needs full history. Review its remote and run git fetch --unshallow there."
    fi
    printf 'Verified %s %s (%s)\n' "$repo" "$tag" "$head"
}

# Keep full history for the two servers so fixes can be traced across releases.
checkout nginx/nginx           release-1.31.11 e9b917e3736f8088f5e950cd118a9767760cb3b4 full
checkout caddyserver/caddy     v2.11.9         0d98caea58f794f88e709b1bef2880996a471bca full
checkout nginx/nginx-acme      v0.4.2          0e2edfb58fca6fa383510e8e274ac46008ef8dcd shallow
checkout caddyserver/certmagic v0.25.6         23f4deea4a5f1e933dbca570ae3d9ce87a6d1fe7 shallow
checkout nginx/nginx-tests     untagged        7a546259fcf1445a31c3b655943f5a069cfc4151 full
