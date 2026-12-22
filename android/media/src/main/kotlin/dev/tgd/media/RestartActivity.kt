package dev.tgd.media

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Process

/**
 * Starts the app's main activity in a fresh process ([OneActivityApp]). It has a process of its own, shows nothing and
 * is gone at once.
 */
class RestartActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Normally dead already: it kills itself after starting this.
        intent.getIntExtra(EXTRA_PID, 0).takeIf { it > 0 }?.let(Process::killProcess)
        val main = Intent()
            .setClassName(this, OneActivityApp.MAIN_ACTIVITY)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION)
        intent.getBundleExtra(EXTRA_EXTRAS)?.let(main::putExtras)
        intent.getStringExtra(OneActivityApp.EXTRA_UI_STATE)?.let { main.putExtra(OneActivityApp.EXTRA_UI_STATE, it) }
        startActivity(main)
        finish()
        Runtime.getRuntime().exit(0)
    }

    companion object {
        const val EXTRA_PID = "pid"
        const val EXTRA_EXTRAS = "extras"
    }
}
