#!/bin/sh
# Uploads one AAB to a Google Play track through the Play Developer API (ADR 20261220-91 §6.4):
# edits.insert -> edits.bundles.upload -> edits.tracks.update -> edits.commit.
#
#   PLAY_ACCESS_TOKEN=… scripts/play-upload.sh <package> <aab> <track> [release name]
#
# PLAY_ACCESS_TOKEN is an OAuth access token with the androidpublisher scope for an account that has release
# rights in Play Console (in CI: the tgd-android-release service account through Workload Identity Federation).
# <track> is the API name, e.g. "internal" or "automotive:qa" (the car's internal testing). A never-published app accepts only draft
# releases, so a "completed" release that Play refuses as such is sent again as a draft (then roll it out once in
# Play Console). Prints the versionCode it uploaded; never prints the token.
set -eu
pkg="$1" aab="$2" track="$3" name="${4:-}"
: "${PLAY_ACCESS_TOKEN:?PLAY_ACCESS_TOKEN is not set}"
api="https://androidpublisher.googleapis.com/androidpublisher/v3/applications/$pkg"
auth="Authorization: Bearer $PLAY_ACCESS_TOKEN"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

call() { # method url [curl args…] -> body on stdout, fails on HTTP >= 400 with the body on stderr
    method="$1" url="$2"
    shift 2
    code="$(curl -sS -o "$tmp/body" -w '%{http_code}' -X "$method" -H "$auth" "$@" "$url")"
    if [ "$code" -ge 400 ]; then
        echo "$method ${url%%\?*} -> HTTP $code" >&2
        cat "$tmp/body" >&2
        return 1
    fi
    cat "$tmp/body"
}
field() { python3 -c "import json,sys; print(json.load(sys.stdin)[sys.argv[1]])" "$1"; }

edit="$(call POST "$api/edits" -H 'Content-Type: application/json' -d '{}' | field id)"
version="$(call POST "https://androidpublisher.googleapis.com/upload/androidpublisher/v3/applications/$pkg/edits/$edit/bundles?uploadType=media" \
    -H 'Content-Type: application/octet-stream' --data-binary "@$aab" | field versionCode)"

release() { # status
    python3 -c 'import json,sys
r={"versionCodes":[sys.argv[1]],"status":sys.argv[2]}
if sys.argv[3]: r["name"]=sys.argv[3]
print(json.dumps({"track":sys.argv[4],"releases":[r]}))' "$version" "$1" "$name" "$track"
}
if ! call PUT "$api/edits/$edit/tracks/$track" -H 'Content-Type: application/json' -d "$(release completed)" >/dev/null 2>"$tmp/err"; then
    if grep -qi 'draft' "$tmp/err"; then
        echo "Play accepts only a draft on this app (never published): uploading as a draft." >&2
        call PUT "$api/edits/$edit/tracks/$track" -H 'Content-Type: application/json' -d "$(release draft)" >/dev/null
    else
        cat "$tmp/err" >&2
        exit 1
    fi
fi
call POST "$api/edits/$edit:commit" >/dev/null
echo "$pkg versionCode $version -> $track"
