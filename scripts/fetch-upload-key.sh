#!/bin/sh
# Fetches the Play upload key from Secret Manager (GCP traktor-toni-2025) into a private directory and prints the
# two environment variables scripts/android-release.gradle reads. Never prints the key or its password.
#
#   eval "$(scripts/fetch-upload-key.sh "$(mktemp -d)")"      # then build; rm -rf the directory afterwards
#
# Secrets: tgd-android-upload-keystore (base64 of the PKCS12 keystore, alias "upload") and
# tgd-android-upload-keystore-password. GCLOUD_ACCOUNT picks the gcloud account; CI authenticates through Workload
# Identity Federation and needs none.
set -eu
dir="${1:?usage: $0 <private directory>}"
project="${TGD_GCP_PROJECT:-traktor-toni-2025}"
umask 077
mkdir -p "$dir"
account=""
[ -n "${GCLOUD_ACCOUNT:-}" ] && account="--account=$GCLOUD_ACCOUNT"
# shellcheck disable=SC2086 # empty $account is meant to vanish
gcloud $account secrets versions access latest --project "$project" --secret tgd-android-upload-keystore \
    | base64 -d > "$dir/upload.p12"
# shellcheck disable=SC2086
gcloud $account secrets versions access latest --project "$project" --secret tgd-android-upload-keystore-password \
    > "$dir/upload.pass"
[ -s "$dir/upload.p12" ] && [ -s "$dir/upload.pass" ] || { echo "empty key material from Secret Manager" >&2; exit 1; }
echo "export TGD_UPLOAD_KEYSTORE='$dir/upload.p12' TGD_UPLOAD_KEYSTORE_PASSWORD_FILE='$dir/upload.pass'"
