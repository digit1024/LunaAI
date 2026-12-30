package com.luna.mobile

import android.app.Activity
import android.app.role.RoleManager
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Intent
import android.os.Build
import android.provider.Settings

/** Whether Luna is the phone's digital assistant, and where to choose it. */
class AssistantRole(private val activity: Activity) {
    /** "yes", "no", "unavailable" (no such choice here) or "unknown". */
    fun state(): String {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val roles = activity.getSystemService(RoleManager::class.java)
                ?: return "unknown"
            return when {
                !roles.isRoleAvailable(RoleManager.ROLE_ASSISTANT) -> "unavailable"
                roles.isRoleHeld(RoleManager.ROLE_ASSISTANT) -> "yes"
                else -> "no"
            }
        }
        return try {
            // Before roles. Not a public name, so it may be missing.
            val chosen = Settings.Secure.getString(activity.contentResolver, "assistant")
            when {
                chosen == null -> "unknown"
                ComponentName.unflattenFromString(chosen)?.packageName ==
                    activity.packageName -> "yes"
                else -> "no"
            }
        } catch (e: Exception) {
            "unknown"
        }
    }

    /** Opens the closest screen that this phone has. */
    fun openSettings(): Boolean = listOf(
        Settings.ACTION_VOICE_INPUT_SETTINGS,
        Settings.ACTION_MANAGE_DEFAULT_APPS_SETTINGS,
        Settings.ACTION_SETTINGS,
    ).any { action ->
        try {
            activity.startActivity(Intent(action))
            true
        } catch (e: ActivityNotFoundException) {
            false
        } catch (e: SecurityException) {
            false
        }
    }
}
