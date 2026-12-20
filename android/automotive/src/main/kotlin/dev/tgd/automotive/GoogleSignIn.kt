package dev.tgd.automotive

import android.app.Activity

/**
 * TODO(real sign-in): Google sign-in for the car, ADR 20261220-52 §1-2 and §7. Not wired yet, because it needs
 * an OAuth client of type **Android** in GCP project `traktor-toni-2025` that does not exist yet:
 * application id `io.github.toini.cloudbooth.car` plus the SHA-1 of each signing key (the debug keystore, and Play App Signing's
 * key for the internal testing track). Its client id then goes into the server's `RemoteAuth__GoogleClientIds`
 * and into [ANDROID_CLIENT_ID] here.
 *
 * Then: obtain an authorization code with the `drive.readonly` scope (the system browser with PKCE, as the ADR
 * describes, where the car allows it), and hand it to `TgdClient.completeDeviceSignIn(code, verifier,
 * redirectUri, clientId)`. Store the returned device session with
 * `CredentialStore.signInWithDeviceSession(serverUrl, session)`, then call `PlaybackService.signInChanged()`.
 * Everything after the code (refresh, streaming, sign-out) is already implemented and tested in `mobile-ffi`.
 */
object GoogleSignIn {
    /** Set once the Android OAuth client exists. */
    const val ANDROID_CLIENT_ID: String = ""

    val isConfigured: Boolean get() = ANDROID_CLIENT_ID.isNotEmpty()

    @Suppress("UNUSED_PARAMETER")
    fun start(activity: Activity) {
        throw UnsupportedOperationException("Google sign-in needs the Android OAuth client (see GoogleSignIn.kt)")
    }
}
