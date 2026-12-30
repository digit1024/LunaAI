package com.luna.mobile

import android.app.Activity
import android.app.KeyguardManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.widget.Toast

/**
 * The call for the phone's digital assistant. An activity for ACTION_ASSIST is
 * all that Android asks of an assistant app; Luna gets to see nothing of the
 * screen.
 *
 * Shows nothing itself: it has the phone unlocked if needed and opens the app.
 * Any app can send this intent, so nothing in it is read, and it can do no more
 * than the gesture does.
 */
class AssistActivity : Activity() {
    private var called = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        called = SystemClock.elapsedRealtime()
        val replayed = savedInstanceState != null ||
            intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (replayed) finish() else unlockAndOpen()
    }

    /** Called again while the phone asks for the unlock: ask once more. */
    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        unlockAndOpen()
    }

    private fun unlockAndOpen() {
        val keyguard = getSystemService(KeyguardManager::class.java)
        if (!keyguard.isKeyguardLocked) {
            open()
        } else if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            Toast.makeText(this, R.string.assist_unlock_first, Toast.LENGTH_LONG).show()
            finish()
        } else {
            // This activity may be in front of the lock screen (it is empty);
            // the app itself never is.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
                setShowWhenLocked(true)
            } else {
                @Suppress("DEPRECATION")
                window.addFlags(android.view.WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED)
            }
            // The time the user needs is not Luna's.
            window.decorView.post { requestUnlock(keyguard) }
        }
    }

    private fun requestUnlock(keyguard: KeyguardManager) {
        if (isFinishing || Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        keyguard.requestDismissKeyguard(this, object : KeyguardManager.KeyguardDismissCallback() {
            override fun onDismissSucceeded() {
                called = SystemClock.elapsedRealtime()
                open()
            }

            override fun onDismissCancelled() = finish()
            override fun onDismissError() = finish()
        })
    }

    private fun open() {
        if (isFinishing) return
        AssistantCall.arrived(called)
        startActivity(
            Intent(this, MainActivity::class.java).addFlags(
                // The one that is there already, without what covers it.
                Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or
                    Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_NO_ANIMATION,
            ),
        )
        finish()
    }
}

/**
 * A call that the app has not answered yet. Kept in memory and not in an
 * intent, which Android would hand out again after a rotation or from the list
 * of recent apps.
 */
object AssistantCall {
    /** Longer than any start of the app; an older call would come as a surprise. */
    private const val MAX_AGE_MS = 20_000L
    private var at: Long? = null

    fun arrived(time: Long) {
        at = time
    }

    val isWaiting: Boolean
        get() = at?.let { SystemClock.elapsedRealtime() - it < MAX_AGE_MS } ?: false

    /** Milliseconds since the call, once; null when there is none. */
    fun take(): Long? {
        val age = at?.let { SystemClock.elapsedRealtime() - it }
        at = null
        return age?.takeIf { it < MAX_AGE_MS }
    }
}
