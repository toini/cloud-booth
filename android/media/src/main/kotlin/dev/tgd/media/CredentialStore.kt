package dev.tgd.media

import android.content.Context
import android.content.SharedPreferences
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey

/**
 * Where the app keeps who it is signed in as (ADR 20261220-52 §6): EncryptedSharedPreferences, with the
 * key in Android Keystore. Nothing read from here is ever logged.
 *
 * Two kinds of sign-in:
 * - a **device session** (`d1.…`) from `POST /api/auth/device/code`, refreshed through the server;
 * - a **development access token**, only from the debug build's sign-in against a Development server with
 *   `RemoteAuth__FakeUsers`. It is used as is and never refreshed.
 */
class CredentialStore(context: Context) {
    private val prefs: SharedPreferences = EncryptedSharedPreferences.create(
        context,
        FILE,
        MasterKey.Builder(context).setKeyScheme(MasterKey.KeyScheme.AES256_GCM).build(),
        EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
        EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM,
    )

    val serverUrl: String? get() = prefs.getString(KEY_SERVER, null)

    /** Replaces Google's Drive API host; only the debug build's fake Drive sets it. */
    val driveApiBase: String? get() = prefs.getString(KEY_DRIVE, null)

    val deviceSession: String? get() = prefs.getString(KEY_DEVICE_SESSION, null)

    val developmentToken: String? get() = prefs.getString(KEY_DEV_TOKEN, null)

    val isSignedIn: Boolean
        get() = serverUrl != null && (deviceSession != null || developmentToken != null)

    /** [driveApiBase]: the fake Drive of a debug run; null for Google's. */
    fun signInWithDeviceSession(serverUrl: String, deviceSession: String, driveApiBase: String? = null) {
        prefs.edit()
            .clear()
            .putString(KEY_SERVER, serverUrl)
            .putString(KEY_DEVICE_SESSION, deviceSession)
            .putString(KEY_DRIVE, driveApiBase?.takeIf { it.isNotBlank() })
            .apply()
    }

    fun signInForDevelopment(serverUrl: String, accessToken: String, driveApiBase: String?) {
        prefs.edit()
            .clear()
            .putString(KEY_SERVER, serverUrl)
            .putString(KEY_DEV_TOKEN, accessToken)
            .putString(KEY_DRIVE, driveApiBase?.takeIf { it.isNotBlank() })
            .apply()
    }

    /** The server reseals the session on every refresh; keep the newest. */
    fun replaceDeviceSession(deviceSession: String) {
        prefs.edit().putString(KEY_DEVICE_SESSION, deviceSession).apply()
    }

    fun signOut() {
        prefs.edit().clear().apply()
    }

    private companion object {
        const val FILE = "tgd_credentials"
        const val KEY_SERVER = "server_url"
        const val KEY_DRIVE = "drive_api_base"
        const val KEY_DEVICE_SESSION = "device_session"
        const val KEY_DEV_TOKEN = "development_token"
    }
}
