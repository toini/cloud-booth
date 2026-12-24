package dev.tgd.automotive

import android.app.Activity
import android.content.ComponentName
import android.graphics.Bitmap
import android.graphics.Color
import android.media.browse.MediaBrowser
import android.media.session.MediaController
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import dev.tgd.media.Failures
import dev.tgd.media.PlaybackService
import dev.tgd.media.TgdRepository
import java.util.concurrent.Executors

/**
 * The only screen of the car app besides the system media UI, and only usable while parked.
 *
 * - **Sign in**: pairing from a signed-in browser (ADR 20261220-52, amendment 2026-12-21). The screen shows a code
 *   and a QR code of the approve page; once someone signed in on the website approves it there, the car has its own
 *   device session. The car cannot get Drive access from Google itself while the OAuth project is unverified.
 * - **Sign out**: what the screen offers while signed in; the car's settings button for this app opens it.
 * - **Development sign-in** (debug builds only): a server URL and an access token, for a Development server with
 *   `RemoteAuth__FakeUsers` (the token is one of its keys), plus an optional Drive API base for the fake Drive
 *   (`tests/e2e/fake-drive.mjs`). The same values can come as intent extras `server`, `token` and `drive`, so
 *   an emulator run is scriptable:
 *   `adb shell am start --user current -n io.github.toini.cloudbooth.car/dev.tgd.automotive.SignInActivity --es server … --es token … --es drive …`
 * - **A voice request** (debug builds only): `--es say "play my warm-up playlist"` sends it to the media service as an
 *   assistant does, with the other extras along; the emulator has no assistant.
 */
class SignInActivity : Activity() {
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private lateinit var status: TextView
    private lateinit var code: TextView
    private lateinit var qr: ImageView
    @Volatile private var pairing = false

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
        val signedIn = repo.credentials.isSignedIn
        root.addView(text(getString(if (signedIn) R.string.app_name else R.string.sign_in_title), 28f))
        status = text(if (signedIn) "Signed in." else "Not signed in.", 18f)
        root.addView(status)

        root.addView(Button(this).apply {
            text = if (signedIn) "Sign out" else "Sign in"
            setOnClickListener {
                if (signedIn) {
                    isEnabled = false
                    signOut()
                } else {
                    startPairing(intent.getStringExtra("server").orEmpty(), intent.getStringExtra("drive").orEmpty())
                }
            }
        })
        root.addView(Button(this).apply {
            text = "Close"
            setOnClickListener { finish() }
        })
        code = text("", 34f)
        root.addView(code)
        qr = ImageView(this)
        root.addView(qr)

        if (BuildConfig.DEBUG) {
            val server = field("Server URL", intent.getStringExtra("server") ?: "http://10.0.2.2:8080")
            val token = field("Access token (RemoteAuth__FakeUsers)", intent.getStringExtra("token") ?: "", secret = true)
            val drive = field("Drive API base (fake Drive, optional)", intent.getStringExtra("drive") ?: "http://10.0.2.2:5390")
            listOf(server, token, drive).forEach { root.addView(it, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT)) }
            root.addView(Button(this).apply {
                text = "Development sign-in"
                setOnClickListener { signInForDevelopment(server.value(), token.value(), drive.value()) }
            })
            intent.getStringExtra("say")?.let(::say)
            if (intent.hasExtra("server") && intent.hasExtra("token")) {
                signInForDevelopment(server.value(), token.value(), drive.value())
            } else if (intent.getBooleanExtra("pair", false)) {
                // `--ez pair true` (with `--es server`, `--es drive`): start pairing at once, for a scripted run.
                startPairing(intent.getStringExtra("server").orEmpty(), intent.getStringExtra("drive").orEmpty())
            }
        }

        setContentView(root)
    }

    private fun say(phrase: String) {
        lateinit var browser: MediaBrowser
        browser = MediaBrowser(this, ComponentName(this, PlaybackService::class.java), object : MediaBrowser.ConnectionCallback() {
            override fun onConnected() {
                MediaController(this@SignInActivity, browser.sessionToken).transportControls.playFromSearch(phrase, intent.extras)
                main.postDelayed({
                    browser.disconnect()
                    finish()
                }, 1000)
            }
        }, null)
        browser.connect()
    }

    /** Stops the music, forgets the sign-in and shows this screen signed out. */
    private fun signOut() {
        status.text = "Signing out…"
        io.execute {
            PlaybackService.stopPlayback()
            TgdRepository.get(this).signOut()
            PlaybackService.signInChanged()
            runOnUiThread {
                intent.replaceExtras(null as Bundle?) // A debug run's extras would sign in again.
                recreate()
            }
        }
    }

    /** Pairing: show the code and QR code, poll until the browser approves or the code expires. */
    /** [server] and [drive] (fake Drive) count in debug builds only; release builds pair with production. */
    private fun startPairing(server: String, drive: String) {
        status.text = "Getting a code…"
        pairing = true
        io.execute {
            val repo = TgdRepository.get(this)
            try {
                val debugServer = BuildConfig.DEBUG && server.isNotBlank()
                val started = repo.startPairing(
                    if (debugServer) server else TgdRepository.PROD_SERVER,
                    "Cloud Booth in ${Build.MANUFACTURER} ${Build.MODEL} (car)",
                    if (debugServer) drive.ifBlank { null } else null,
                )
                val bitmap = qrBitmap(started.qrRows())
                val interval = started.intervalSeconds() * 1000
                runOnUiThread {
                    code.text = started.code()
                    qr.setImageBitmap(bitmap)
                    status.text = "On your phone, scan the code or open ${started.url().substringBefore("?")} and enter ${started.code()}. " +
                        "Sign in on the website first if it asks."
                }
                poll(interval)
            } catch (e: Exception) {
                val why = Failures.readable(this, "getting a code", e)
                runOnUiThread { status.text = why }
            }
        }
    }

    private fun poll(intervalMs: Long) {
        main.postDelayed({
            if (!pairing || isFinishing) return@postDelayed
            io.execute {
                val repo = TgdRepository.get(this)
                val message = try {
                    when (repo.pollPairing()) {
                        TgdRepository.PairingResult.PENDING -> null
                        TgdRepository.PairingResult.EXPIRED -> "The code expired. Press Sign in for a new one."
                        // Not after the collection has loaded: the car's media screen loads it, and shows that it does.
                        TgdRepository.PairingResult.SIGNED_IN -> {
                            PlaybackService.signInChanged()
                            "Signed in. Your collection is loading."
                        }
                    }
                } catch (e: Exception) {
                    null // A network blip: keep polling until the code expires.
                }
                runOnUiThread {
                    if (message == null) {
                        poll(intervalMs)
                    } else {
                        pairing = false
                        status.text = message
                        code.text = ""
                        qr.setImageDrawable(null)
                        if (message.startsWith("Signed in")) finish()
                    }
                }
            }
        }, intervalMs)
    }

    /** The QR rows (`1` dark) as a bitmap with a four-module quiet zone, big enough to scan off the car's screen. */
    private fun qrBitmap(rows: List<String>): Bitmap? {
        if (rows.isEmpty()) return null
        val modules = rows.size + 8
        val scale = (480 / modules).coerceAtLeast(4)
        val bitmap = Bitmap.createBitmap(modules * scale, modules * scale, Bitmap.Config.ARGB_8888)
        bitmap.eraseColor(Color.WHITE)
        rows.forEachIndexed { y, row ->
            row.forEachIndexed { x, c ->
                if (c == '1') {
                    for (dy in 0 until scale) for (dx in 0 until scale) {
                        bitmap.setPixel((x + 4) * scale + dx, (y + 4) * scale + dy, Color.BLACK)
                    }
                }
            }
        }
        return bitmap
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
                Failures.readable(this, "signing in", e)
            }
            runOnUiThread {
                status.text = message
                if (message.startsWith("Signed in")) finish()
            }
        }
    }

    override fun onDestroy() {
        pairing = false
        main.removeCallbacksAndMessages(null)
        io.shutdown()
        super.onDestroy()
    }
}
