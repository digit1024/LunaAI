package com.luna.mobile

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.util.concurrent.Executors

/** Android side of lib/phone/phone_platform.dart. */
class PhoneChannel(
    private val activity: Activity,
    private val isInFront: () -> Boolean,
) : MethodChannel.MethodCallHandler {
    private val actions = PhoneActions(activity, isInFront)
    private val data = PhoneData(activity.applicationContext)
    private val reader = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var asking: MethodChannel.Result? = null

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "alarm", "timer", "event", "open_app", "open_uri" ->
                answer(result) { actions.run(call) }
            "is_allowed" -> result.success(data.isAllowed(call.argument<String>("source")!!))
            "ask" -> ask(call.argument<String>("source")!!, result)
            "read" -> read(call, result)
            else -> result.notImplemented()
        }
    }

    private fun answer(result: MethodChannel.Result, work: () -> Any?) {
        try {
            result.success(work())
        } catch (e: PhoneProblem) {
            result.error("PHONE", e.message, null)
        } catch (e: Exception) {
            Log.w("Luna", "Phone action failed: ${e.javaClass.simpleName}")
            result.error("PHONE", "Android refused it.", null)
        }
    }

    private fun read(call: MethodCall, result: MethodChannel.Result) {
        val visible = isInFront()
        reader.execute { readInBackground(call, result, visible) }
    }

    private fun readInBackground(call: MethodCall, result: MethodChannel.Result, visible: Boolean) {
        val outcome = runCatching {
            val source = call.argument<String>("source")!!
            if (!data.isAllowed(source)) {
                throw PhoneProblem("Luna is no longer allowed to read this. The user can change it in Luna under Settings > Phone control.")
            }
            when (source) {
                "contacts" -> data.contacts(call.argument<String>("query")!!)
                "calendar" -> data.calendar(
                    call.argument<String>("from")!!, call.argument<Int>("days")!!,
                )
                "location" -> {
                    // Allowed "while using the app"; Android gives nothing otherwise.
                    if (!visible) {
                        throw PhoneProblem("Luna is not on the screen, and may read the location only then. Ask the user to open Luna and to say so again.")
                    }
                    data.location()
                }
                "notifications" -> data.notifications()
                else -> throw PhoneProblem("Unknown source.")
            }
        }
        main.post { answer(result) { outcome.getOrThrow() } }
    }

    /** Asks for access. Answers whether there is some; for notifications the
     *  user decides on a system screen, so that is known only later. */
    private fun ask(source: String, result: MethodChannel.Result) {
        val permissions = PhoneData.permissionsFor(source)
        when {
            data.isAllowed(source) -> result.success(true)
            permissions.isNotEmpty() -> {
                asking?.success(false)
                asking = result
                activity.requestPermissions(permissions, REQUEST)
            }
            else -> {
                try {
                    activity.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                } catch (e: ActivityNotFoundException) {
                    Log.w("Luna", "No settings for access to notifications")
                }
                result.success(false)
            }
        }
    }

    fun onPermissionResult(code: Int, grants: IntArray) {
        if (code != REQUEST) return
        // Of the two for the location, the approximate one is enough.
        asking?.success(PackageManager.PERMISSION_GRANTED in grants)
        asking = null
    }

    fun close() = reader.shutdown()

    private companion object {
        const val REQUEST = 4107
    }
}
