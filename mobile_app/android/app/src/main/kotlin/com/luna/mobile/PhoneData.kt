package com.luna.mobile

import android.Manifest
import android.app.Notification
import android.content.ContentResolver
import android.content.ContentUris
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Process
import android.provider.CalendarContract.Instances
import android.provider.ContactsContract
import android.provider.ContactsContract.CommonDataKinds.Email
import android.provider.ContactsContract.CommonDataKinds.Phone
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationManagerCompat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter

/** Reads what the user allowed. Nothing is kept. Not for the main thread. */
class PhoneData(private val context: Context) {
    private val location = PhoneLocation(context)

    private val resolver: ContentResolver get() = context.contentResolver

    fun isAllowed(source: String): Boolean = when (source) {
        "notifications" ->
            context.packageName in NotificationManagerCompat.getEnabledListenerPackages(context)
        "location" -> location.isAllowed
        else -> permissionsFor(source).let {
            it.isNotEmpty() && it.all { name ->
                context.checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED
            }
        }
    }

    fun location(): Map<String, Any?> = location.read()

    fun contacts(query: String): List<Map<String, Any?>> {
        val uri = Uri.withAppendedPath(
            ContactsContract.Contacts.CONTENT_FILTER_URI, Uri.encode(query),
        )
        val people = linkedMapOf<Long, String>()
        resolver.query(
            uri,
            arrayOf(
                ContactsContract.Contacts._ID,
                ContactsContract.Contacts.DISPLAY_NAME_PRIMARY,
            ),
            null, null, null,
        )?.use {
            while (it.moveToNext() && people.size < MAX_CONTACTS) {
                people[it.getLong(0)] = it.getString(1) ?: ""
            }
        }
        return people.map { (id, name) ->
            mapOf(
                "name" to name,
                "phones" to values(Phone.CONTENT_URI, Phone.NUMBER, Phone.CONTACT_ID, id),
                "emails" to values(Email.CONTENT_URI, Email.ADDRESS, Email.CONTACT_ID, id),
            )
        }
    }

    private fun values(uri: Uri, column: String, idColumn: String, id: Long): List<String> {
        val found = linkedSetOf<String>()
        resolver.query(uri, arrayOf(column), "$idColumn = ?", arrayOf("$id"), null)?.use {
            while (it.moveToNext()) it.getString(0)?.let(found::add)
        }
        return found.toList()
    }

    /** Entries of the visible calendars that touch the [days] days from [from]. */
    fun calendar(from: String, days: Int): Map<String, Any?> {
        val zone = ZoneId.systemDefault()
        val first = LocalDate.parse(from)
        val end = first.plusDays(days.toLong())
        val uri = Instances.CONTENT_URI.buildUpon().let {
            ContentUris.appendId(it, first.atStartOfDay(zone).toInstant().toEpochMilli())
            ContentUris.appendId(it, end.atStartOfDay(zone).toInstant().toEpochMilli() - 1)
            it.build()
        }
        val entries = mutableListOf<Map<String, Any?>>()
        var more = false
        resolver.query(
            uri,
            arrayOf(
                Instances.TITLE, Instances.BEGIN, Instances.END, Instances.ALL_DAY,
                Instances.EVENT_LOCATION, Instances.CALENDAR_DISPLAY_NAME,
            ),
            "${Instances.VISIBLE} = 1", null, "${Instances.BEGIN} ASC",
        )?.use {
            while (it.moveToNext()) {
                val allDay = it.getInt(3) == 1
                // Whole days are stored in UTC, whatever the time zone here.
                val at = if (allDay) ZoneOffset.UTC else zone
                val begin = Instant.ofEpochMilli(it.getLong(1)).atZone(at)
                val until = Instant.ofEpochMilli(it.getLong(2)).atZone(at)
                if (allDay &&
                    (!begin.toLocalDate().isBefore(end) || !until.toLocalDate().isAfter(first))
                ) continue
                if (entries.size == MAX_EVENTS) {
                    more = true
                    break
                }
                entries += mapOf(
                    "title" to it.getString(0),
                    "all_day" to allDay,
                    "start" to if (allDay) "${begin.toLocalDate()}" else MINUTES.format(begin),
                    // The last day itself, not the one after it.
                    "end" to if (allDay) {
                        "${maxOf(begin.toLocalDate(), until.toLocalDate().minusDays(1))}"
                    } else MINUTES.format(until),
                    "location" to it.getString(4)?.takeIf(String::isNotBlank),
                    "calendar" to it.getString(5),
                )
            }
        }
        return mapOf(
            "from" to "$first", "days" to days, "time_zone" to zone.id,
            "events" to entries, "more" to more,
        )
    }

    fun notifications(): List<Map<String, Any?>> {
        val shown = NotificationReader.shown()
            ?: throw PhoneProblem("Android has not connected Luna to the notifications yet. Try again in a moment.")
        return shown
            .filter {
                it.packageName != context.packageName &&
                    it.user == Process.myUserHandle() && // not of the work profile
                    !it.isOngoing &&
                    it.notification.flags and Notification.FLAG_GROUP_SUMMARY == 0 &&
                    it.notification.visibility != Notification.VISIBILITY_SECRET
            }
            .sortedByDescending { it.postTime }
            .take(MAX_NOTIFICATIONS)
            .map {
                val extras = it.notification.extras
                val text = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)
                    ?: extras.getCharSequence(Notification.EXTRA_TEXT)
                mapOf(
                    "app" to appName(it.packageName),
                    "time" to MINUTES.format(
                        Instant.ofEpochMilli(it.postTime).atZone(ZoneId.systemDefault()),
                    ),
                    "title" to masked(extras.getCharSequence(Notification.EXTRA_TITLE)),
                    "text" to masked(text),
                )
            }
    }

    private fun appName(packageName: String): String = try {
        val manager = context.packageManager
        manager.getApplicationLabel(manager.getApplicationInfo(packageName, 0)).toString()
    } catch (e: PackageManager.NameNotFoundException) {
        packageName
    }

    companion object {
        private const val MAX_CONTACTS = 10
        private const val MAX_EVENTS = 50
        private const val MAX_NOTIFICATIONS = 30
        private const val MAX_TEXT = 300
        private val MINUTES = DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm")

        /** Four digits or more, also in groups: sign-in codes above all. */
        private val CODE = Regex("\\d(?:[ \\-]?\\d){3,}")

        fun masked(text: CharSequence?): String? =
            text?.toString()?.replace(CODE, "••••")?.take(MAX_TEXT)

        /** None for notifications: the user allows these on a system screen. */
        fun permissionsFor(source: String): Array<String> = when (source) {
            "contacts" -> arrayOf(Manifest.permission.READ_CONTACTS)
            "calendar" -> arrayOf(Manifest.permission.READ_CALENDAR)
            "location" -> PhoneLocation.PERMISSIONS
            else -> emptyArray()
        }
    }
}

/**
 * Android's way to the notifications. Runs only after the user turned it on in
 * the system settings; does nothing until Luna is asked, and keeps nothing.
 */
class NotificationReader : NotificationListenerService() {
    override fun onListenerConnected() {
        connected = this
    }

    override fun onListenerDisconnected() {
        connected = null
    }

    override fun onDestroy() {
        connected = null
        super.onDestroy()
    }

    companion object {
        @Volatile
        private var connected: NotificationReader? = null

        /** Null while Android has not connected it. */
        fun shown(): List<StatusBarNotification>? = try {
            connected?.activeNotifications?.toList()
        } catch (e: SecurityException) {
            null
        }
    }
}
