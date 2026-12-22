package dev.tgd.media

import android.app.Activity
import android.app.Application
import android.content.Intent
import android.os.Bundle
import android.os.Process

/**
 * The phone/tablet/TV app's Application: gives every [MAIN_ACTIVITY] a process of its own.
 *
 * tao, under the Dioxus UI, runs one activity per process: a second one aborts (`ndk_context` is already set), and the
 * process exits when the first is destroyed. Android does create a second one in a live process: a relaunch that clears
 * the task (a taskbar or launcher start) makes the new activity before it destroys the old one, and a configuration
 * change the manifest cannot list makes the activity again. These callbacks run inside `super.onCreate` and
 * `super.onDestroy`, before the activity reaches the native side, and hand over to [RestartActivity], which starts it in
 * a fresh process.
 */
class OneActivityApp : Application(), Application.ActivityLifecycleCallbacks {
    private var used = false

    override fun onCreate() {
        super.onCreate()
        registerActivityLifecycleCallbacks(this)
    }

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
        if (activity.javaClass.name != MAIN_ACTIVITY) return
        if (!used) {
            used = true
            return
        }
        // Made again rather than started anew: the page the user was on comes back.
        restart(activity, keepPage = savedInstanceState != null)
    }

    /** Made again for a configuration change: the old activity goes first, and would take the process with it. */
    override fun onActivityDestroyed(activity: Activity) {
        if (activity.javaClass.name == MAIN_ACTIVITY && activity.isChangingConfigurations) restart(activity, keepPage = true)
    }

    private fun restart(activity: Activity, keepPage: Boolean) {
        val restart = Intent(activity, RestartActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION)
            .putExtra(RestartActivity.EXTRA_PID, Process.myPid())
        activity.intent?.extras?.let { restart.putExtra(RestartActivity.EXTRA_EXTRAS, it) }
        if (keepPage) restart.putExtra(EXTRA_UI_STATE, lastUiState)
        activity.startActivity(restart)
        Process.killProcess(Process.myPid())
    }

    override fun onActivityStarted(activity: Activity) = Unit
    override fun onActivityResumed(activity: Activity) = Unit
    override fun onActivityPaused(activity: Activity) = Unit
    override fun onActivityStopped(activity: Activity) = Unit
    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit

    companion object {
        const val MAIN_ACTIVITY = "dev.dioxus.main.MainActivity"
        /** On the main activity's intent: the UI state to come back to ([MediaBridge.restoredUiState]). */
        const val EXTRA_UI_STATE = "dev.tgd.media.UI_STATE"

        /** What the UI last asked [MediaBridge.saveUiState] to keep, in this process. */
        @Volatile var lastUiState = ""
    }
}
