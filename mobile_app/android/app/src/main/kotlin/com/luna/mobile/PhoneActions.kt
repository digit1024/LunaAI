package com.luna.mobile

import android.app.Activity
import android.app.KeyguardManager
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Intent
import android.net.Uri
import android.provider.AlarmClock
import android.provider.CalendarContract
import io.flutter.plugin.common.MethodCall
import java.text.Normalizer
import java.util.Locale

/** Says in words, for the model and the user, why something was not done. */
class PhoneProblem(message: String) : Exception(message)

/**
 * What Luna can do on the phone: she hands it to the app in charge. Values are
 * checked in Dart (lib/phone/phone_request.dart), which also asks the user.
 *
 * Android lets only the visible app open others, and fails silently otherwise.
 */
class PhoneActions(private val activity: Activity, private val isInFront: () -> Boolean) {
    /** Returns the name of what was opened, if there is one to tell. */
    fun run(call: MethodCall): String? {
        val locked = activity.getSystemService(KeyguardManager::class.java).isKeyguardLocked
        if (!isInFront() || locked) {
            throw PhoneProblem(
                "Luna is not on the screen, and Android lets only the visible app do this. " +
                    "Ask the user to open Luna and to say so again.",
            )
        }
        val label = call.argument<String>("label")
        when (call.method) {
            "alarm" -> start(
                Intent(AlarmClock.ACTION_SET_ALARM)
                    .putExtra(AlarmClock.EXTRA_HOUR, call.argument<Int>("hour")!!)
                    .putExtra(AlarmClock.EXTRA_MINUTES, call.argument<Int>("minute")!!)
                    .putExtra(AlarmClock.EXTRA_SKIP_UI, true)
                    .apply { label?.let { putExtra(AlarmClock.EXTRA_MESSAGE, it) } },
            )
            "timer" -> start(
                Intent(AlarmClock.ACTION_SET_TIMER)
                    .putExtra(AlarmClock.EXTRA_LENGTH, call.argument<Int>("seconds")!!)
                    .putExtra(AlarmClock.EXTRA_SKIP_UI, true)
                    .apply { label?.let { putExtra(AlarmClock.EXTRA_MESSAGE, it) } },
            )
            "event" -> start(
                Intent(Intent.ACTION_INSERT, CalendarContract.Events.CONTENT_URI)
                    // Small numbers arrive as Int, times as Long.
                    .putExtra(
                        CalendarContract.EXTRA_EVENT_BEGIN_TIME,
                        call.argument<Number>("begin")!!.toLong(),
                    )
                    .putExtra(
                        CalendarContract.EXTRA_EVENT_END_TIME,
                        call.argument<Number>("end")!!.toLong(),
                    )
                    .apply { label?.let { putExtra(CalendarContract.Events.TITLE, it) } },
            )
            "open_app" -> return openApp(call.argument<String>("name")!!)
            "open_uri" -> openUri(Uri.parse(call.argument<String>("uri")!!), call.argument("body"))
        }
        return null
    }

    private fun openUri(uri: Uri, body: String?) = start(
        when (uri.scheme) {
            // Neither calls nor sends anything by itself.
            "tel" -> Intent(Intent.ACTION_DIAL, uri)
            "sms", "mailto" -> Intent(Intent.ACTION_SENDTO, uri)
                .apply { if (uri.scheme == "sms" && body != null) putExtra("sms_body", body) }
            "https" -> Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE)
            "geo", "google.navigation" -> Intent(Intent.ACTION_VIEW, uri)
            else -> throw PhoneProblem("Links of this kind can't be opened.")
        },
    )

    private fun start(intent: Intent) {
        try {
            activity.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: ActivityNotFoundException) {
            throw PhoneProblem("No app on this phone can do that.")
        } catch (e: SecurityException) {
            throw PhoneProblem("The app that would do that does not allow it.")
        }
    }

    private class App(val label: String, val component: ComponentName) {
        val key = simplified(label)
    }

    private fun openApp(name: String): String {
        val wanted = simplified(name)
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val manager = activity.packageManager
        val apps = manager.queryIntentActivities(launcher, 0).map {
            App(
                it.loadLabel(manager).toString(),
                ComponentName(it.activityInfo.packageName, it.activityInfo.name),
            )
        }
        // The closest kind of match that there is.
        val found = sequenceOf<(App) -> Boolean>(
            { it.key == wanted },
            { it.key.startsWith("$wanted ") },
            { it.key.startsWith(wanted) },
            { wanted.length >= 3 && it.key.contains(wanted) },
        ).map { apps.filter(it) }.firstOrNull { it.isNotEmpty() }
            ?: throw PhoneProblem("There is no app called \"$name\" on this phone.")
        if (found.size > 1) {
            val names = found.map { it.label }.distinct().sorted().take(8)
            if (names.size > 1) {
                throw PhoneProblem("Several apps fit: ${names.joinToString()}. Use one of these names.")
            }
        }
        val app = found.first()
        start(
            Intent(launcher).setComponent(app.component)
                .addFlags(Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED),
        )
        return app.label
    }

    companion object {
        /** Without case, accents and signs. */
        private fun simplified(text: String): String =
            Normalizer.normalize(text.replace('ł', 'l').replace('Ł', 'L'), Normalizer.Form.NFD)
                .replace(Regex("\\p{M}+"), "")
                .lowercase(Locale.ROOT)
                .replace(Regex("[^\\p{L}\\p{N}]+"), " ")
                .trim()
    }
}
