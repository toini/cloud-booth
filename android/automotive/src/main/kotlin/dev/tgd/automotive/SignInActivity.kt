package dev.tgd.automotive

import android.app.Activity
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import dev.tgd.media.PlaybackService
import dev.tgd.media.TgdRepository
import java.util.concurrent.Executors

/**
 * The only screen of the car app besides the system media UI, and only usable while parked.
 *
 * - **Sign in with Google**: not wired until the Android OAuth client exists ([GoogleSignIn]).
 * - **Development sign-in** (debug builds only): a server URL and an access token, for a Development server with
 *   `RemoteAuth__FakeUsers` (the token is one of its keys), plus an optional Drive API base for the fake Drive
 *   (`tests/e2e/fake-drive.mjs`). The same values can come as intent extras `server`, `token` and `drive`, so
 *   an emulator run is scriptable:
 *   `adb shell am start --user current -n io.github.toini.cloudbooth.car/dev.tgd.automotive.SignInActivity --es server … --es token … --es drive …`
 */
class SignInActivity : Activity() {
    private val io = Executors.newSingleThreadExecutor()
    private lateinit var status: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val repo = TgdRepository.get(this)
        val pad = (24 * resources.displayMetrics.density).toInt()
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
            gravity = Gravity.CENTER_HORIZONTAL
        }
        fun text(value: String, size: Float) = TextView(this).apply {
            text = value
            textSize = size
        }
        root.addView(text(getString(R.string.sign_in_title), 28f))
        status = text(if (repo.credentials.isSignedIn) "Signed in." else "Not signed in.", 18f)
        root.addView(status)

        root.addView(Button(this).apply {
            text = "Sign in with Google"
            isEnabled = GoogleSignIn.isConfigured
            setOnClickListener { GoogleSignIn.start(this@SignInActivity) }
        })
        if (!GoogleSignIn.isConfigured) {
            root.addView(text("Google sign-in is not set up yet: it needs the app's Android OAuth client.", 16f))
        }

        if (BuildConfig.DEBUG) {
            val server = field("Server URL", intent.getStringExtra("server") ?: "http://10.0.2.2:8080")
            val token = field("Access token (RemoteAuth__FakeUsers)", intent.getStringExtra("token") ?: "", secret = true)
            val drive = field("Drive API base (fake Drive, optional)", intent.getStringExtra("drive") ?: "http://10.0.2.2:5390")
            listOf(server, token, drive).forEach { root.addView(it, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT)) }
            root.addView(Button(this).apply {
                text = "Development sign-in"
                setOnClickListener { signInForDevelopment(server.value(), token.value(), drive.value()) }
            })
            if (intent.hasExtra("server") && intent.hasExtra("token")) {
                signInForDevelopment(server.value(), token.value(), drive.value())
            }
        }

        if (repo.credentials.isSignedIn) {
            root.addView(Button(this).apply {
                text = "Sign out"
                setOnClickListener {
                    io.execute {
                        repo.signOut()
                        PlaybackService.signInChanged()
                        runOnUiThread { status.text = "Signed out." }
                    }
                }
            })
        }
        setContentView(root)
    }

    private fun field(hint: String, value: String, secret: Boolean = false) = EditText(this).apply {
        this.hint = hint
        setText(value)
        isSingleLine = true
        inputType = if (secret) {
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        } else {
            InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        }
    }

    private fun EditText.value() = text.toString().trim()

    private fun signInForDevelopment(server: String, token: String, drive: String) {
        if (!BuildConfig.DEBUG || server.isEmpty() || token.isEmpty()) return
        status.text = "Signing in…"
        val repo = TgdRepository.get(this)
        io.execute {
            val message = try {
                repo.credentials.signInForDevelopment(server, token, drive.ifEmpty { null })
                repo.reset()
                val library = repo.loadLibrary(force = true)
                PlaybackService.signInChanged()
                "Signed in: ${library.sets.size} sets, ${library.playableTrackCount} playable tracks."
            } catch (e: Exception) {
                // The message names the failure, never the token.
                "Sign-in failed: ${e.javaClass.simpleName} ${e.message ?: ""}"
            }
            runOnUiThread {
                status.text = message
                if (message.startsWith("Signed in")) finish()
            }
        }
    }

    override fun onDestroy() {
        io.shutdown()
        super.onDestroy()
    }
}
