#!/bin/sh
# Builds Cloud Booth for Android (phone, tablet, Google TV) as one universal APK:
# arm64-v8a, armeabi-v7a (32-bit Bravia TVs) and x86_64. Writes target/android/cloud-booth-<profile>.apk.
#
#   crates/app/build-android.sh [debug|release] [abi …]   # default: debug, all three ABIs
#
# Steps, in this order because dx copies android/media into its generated Gradle project as is:
# 1. scripts/build-mobile-ffi.sh fills android/media/generated/ (libtgd_mobile_ffi.so per ABI and the UniFFI
#    Kotlin bindings). The module's own buildRustFfi task cannot run inside dx's copy, so it must be there first.
# 2. One `dx build --platform android --target <triple>` per ABI. Each puts its libmain.so into
#    jniLibs/<abi> of the same Gradle project and runs Gradle, so the last run packs all of them.
#
# 3. "release" with TGD_UPLOAD_KEYSTORE set (scripts/fetch-upload-key.sh): Gradle builds the release variant of
#    the same project, signed with the Play upload key through scripts/android-release.gradle, as an APK and an
#    AAB (target/android/cloud-booth-release.{apk,aab}). versionCode is `git rev-list --count HEAD`.
#
# "release" without the key builds the Rust optimised, but the APK is still Gradle's debug variant (dx 0.7 builds
# a release APK only with a signing config), so it is debuggable and offers the development sign-in.
# Needs JAVA_HOME (JDK 17), ANDROID_HOME with NDK 28.2.13676358, cargo-ndk, dx 0.7.12.
set -eu
cd "$(dirname "$0")/../.."
profile="${1:-debug}"
[ $# -gt 0 ] && shift
case "$profile" in
    debug) ffi_flag="" dx_flag="" ;;
    release) ffi_flag="--release" dx_flag="--release" ;;
    *) echo "usage: $0 [debug|release] [abi …]" >&2; exit 2 ;;
esac
abis="${*:-arm64-v8a armeabi-v7a x86_64}"

: "${ANDROID_HOME:=${ANDROID_SDK_ROOT:-}}"
if [ -z "${ANDROID_NDK_HOME:-}" ] && [ -n "$ANDROID_HOME" ]; then
    ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME"/ndk/* 2>/dev/null | sort -V | tail -1)"
fi
export ANDROID_HOME ANDROID_NDK_HOME

# shellcheck disable=SC2086 # word splitting is wanted
scripts/build-mobile-ffi.sh $ffi_flag $abis

for abi in $abis; do
    case "$abi" in
        arm64-v8a) triple=aarch64-linux-android ;;
        armeabi-v7a) triple=armv7-linux-androideabi ;;
        x86_64) triple=x86_64-linux-android ;;
        *) echo "unknown ABI $abi" >&2; exit 2 ;;
    esac
    # shellcheck disable=SC2086
    dx build --package app --platform android --target "$triple" $dx_flag
done

project="target/dx/app/$profile/android/app"
mkdir -p target/android
if [ "$profile" = release ] && [ -n "${TGD_UPLOAD_KEYSTORE:-}" ]; then
    (cd "$project" && ./gradlew -q -I "$OLDPWD/scripts/android-release.gradle" :app:assembleRelease :app:bundleRelease)
    cp "$project/app/build/outputs/apk/release/app-release.apk" target/android/cloud-booth-release.apk
    cp "$project/app/build/outputs/bundle/release/app-release.aab" target/android/cloud-booth-release.aab
    echo "Cloud Booth ($abis, signed release): target/android/cloud-booth-release.apk and .aab"
    exit 0
fi
cp "$project/app/build/outputs/apk/debug/app-debug.apk" "target/android/cloud-booth-$profile.apk"
echo "Cloud Booth ($abis, $profile): target/android/cloud-booth-$profile.apk"
