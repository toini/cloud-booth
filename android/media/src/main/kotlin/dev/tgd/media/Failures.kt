package dev.tgd.media

import android.content.Context
import android.util.Log
import dev.tgd.ffi.TgdException

/**
 * What a failure says on a screen, in the car, on the TV and on the phone: one short sentence. The exception itself, with its class
 * and its stack, goes to the log only.
 */
object Failures {
    private const val TAG = "Failures"

    /** The sentence for [e], after logging [e] as what failed while [doing]. */
    fun readable(context: Context, doing: String, e: Throwable): String {
        // Never an address or a token: these exceptions name neither.
        Log.w(TAG, "$doing: ${e.javaClass.simpleName}: ${e.message}")
        return context.getString(textOf(e))
    }

    internal fun textOf(e: Throwable): Int = when (e) {
        is SignedOutException, is TgdException.SignedOut, is TgdException.Unauthorized, is TgdException.DriveUnauthorized ->
            R.string.tgd_sign_in_needed
        is TgdException.NotAllowed -> R.string.tgd_not_allowed
        is TgdException.Network, is java.io.IOException, is java.util.concurrent.TimeoutException -> R.string.tgd_no_connection
        is TgdException.Server -> R.string.tgd_server_problem
        is TgdException.NotFound -> R.string.tgd_not_found
        is TgdException.Playback -> R.string.tgd_cannot_play
        else -> R.string.tgd_something_failed
    }
}
