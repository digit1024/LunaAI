package com.luna.mobile

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationManager
import android.os.SystemClock
import androidx.core.location.LocationManagerCompat
import androidx.core.os.CancellationSignal
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * Where the phone is, once and only when asked. The user chooses in Android's
 * question whether that is precise or approximate.
 */
class PhoneLocation(private val context: Context) {
    private fun has(permission: String) =
        context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    private val isPrecise get() = has(Manifest.permission.ACCESS_FINE_LOCATION)

    val isAllowed get() = isPrecise || has(Manifest.permission.ACCESS_COARSE_LOCATION)

    /** Takes up to [WAIT_MS]. Not for the main thread. */
    @SuppressLint("MissingPermission") // the caller checks isAllowed
    fun read(): Map<String, Any?> {
        val manager = context.getSystemService(LocationManager::class.java)
        if (!LocationManagerCompat.isLocationEnabled(manager)) {
            throw PhoneProblem("Location is turned off in the settings of the phone.")
        }
        val known = manager.allProviders
        val providers = PROVIDERS.filter {
            it in known && manager.isProviderEnabled(it) &&
                (isPrecise || it != LocationManager.GPS_PROVIDER)
        }
        val recent = providers.mapNotNull { manager.getLastKnownLocation(it) }
        val best = recent.filter { ageSeconds(it) <= FRESH_S }.minByOrNull { it.accuracy }
            ?.takeIf { it.accuracy <= GOOD_M || !isPrecise }
            ?: current(manager, providers)
            // Better than nothing; its age is told.
            ?: recent.filter { ageSeconds(it) <= OLD_S }.minByOrNull { ageSeconds(it) }
            ?: throw PhoneProblem("The phone could not find out where it is, for example because it is indoors.")
        return mapOf(
            "latitude" to best.latitude,
            "longitude" to best.longitude,
            "accuracy_m" to best.accuracy.toInt(),
            "age_seconds" to ageSeconds(best),
            "precise_allowed" to isPrecise,
        )
    }

    /** Asks all [providers] and stops at the first good answer. */
    @SuppressLint("MissingPermission")
    private fun current(manager: LocationManager, providers: List<String>): Location? {
        val answers = LinkedBlockingQueue<Result<Location?>>()
        val cancel = CancellationSignal()
        for (provider in providers) {
            LocationManagerCompat.getCurrentLocation(
                manager, provider, cancel, { it.run() },
            ) { answers.add(Result.success(it)) }
        }
        val end = SystemClock.elapsedRealtime() + WAIT_MS
        var best: Location? = null
        for (i in providers.indices) {
            val left = end - SystemClock.elapsedRealtime()
            val answer = answers.poll(left.coerceAtLeast(0), TimeUnit.MILLISECONDS) ?: break
            val location = answer.getOrNull() ?: continue
            if (best == null || location.accuracy < best.accuracy) best = location
            if (location.accuracy <= GOOD_M) break
        }
        cancel.cancel()
        return best
    }

    private fun ageSeconds(location: Location): Long =
        (SystemClock.elapsedRealtimeNanos() - location.elapsedRealtimeNanos) / 1_000_000_000

    companion object {
        val PERMISSIONS = arrayOf(
            Manifest.permission.ACCESS_COARSE_LOCATION,
            Manifest.permission.ACCESS_FINE_LOCATION,
        )

        /** The first is LocationManager.FUSED_PROVIDER, public since Android 12. */
        private val PROVIDERS = listOf(
            "fused", LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER,
        )
        private const val WAIT_MS = 20_000L
        private const val GOOD_M = 100f
        private const val FRESH_S = 60L
        private const val OLD_S = 30 * 60L
    }
}
