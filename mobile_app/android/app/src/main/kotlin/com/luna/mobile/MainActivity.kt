package com.luna.mobile

import android.app.Activity
import android.app.KeyguardManager
import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.drawable.ColorDrawable
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.media.audiofx.AcousticEchoCanceler
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.speech.RecognizerIntent
import com.google.android.gms.wearable.MessageClient
import com.google.android.gms.wearable.Wearable
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.EventChannel
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private val SPEECH_CHANNEL = "com.luna.mobile.wear/speech"
    private val WEAR_SYNC_CHANNEL = "com.luna.mobile/wear_sync"
    // Receives config pushed from the phone — used when this APK runs on the watch
    private val CONFIG_SYNC_CHANNEL = "com.luna.mobile.wear/config_sync"
    private val VOICE_AUDIO_CHANNEL = "com.luna.mobile/voice_audio"
    private val APPEARANCE_CHANNEL = "com.luna.mobile/appearance"
    private val ASSISTANT_CHANNEL = "com.luna.mobile/assistant"
    private val PHONE_CHANNEL = "com.luna.mobile/phone"
    private val SPEECH_REQUEST_CODE = 100
    private var pendingResult: MethodChannel.Result? = null
    private val mainHandler = Handler(Looper.getMainLooper())

    private var assistantChannel: MethodChannel? = null
    private var isInFront = false
    private var phoneChannel: PhoneChannel? = null

    private var configEventSink: EventChannel.EventSink? = null
    private val messageListener = MessageClient.OnMessageReceivedListener { event ->
        if (event.path == "/luna/config") {
            val json = String(event.data, Charsets.UTF_8)
            mainHandler.post { configEventSink?.success(json) }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // The first Flutter frame shows the same moon in the same place, so
            // the splash goes at once instead of sliding away.
            splashScreen.setOnExitAnimationListener { it.remove() }
        }
    }

    /**
     * Makes the next start look like the app: light or dark as chosen in Luna,
     * and in the colours of its theme. Both are remembered by Android 12+.
     */
    private fun applyAppearance(mode: String, splashTheme: String, background: Int) {
        // Seen behind Flutter, e.g. while the window changes its size.
        window.setBackgroundDrawable(ColorDrawable(background))
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val nightMode = when (mode) {
            "light" -> UiModeManager.MODE_NIGHT_NO
            "dark" -> UiModeManager.MODE_NIGHT_YES
            else -> UiModeManager.MODE_NIGHT_AUTO // for an app: like the system
        }
        // No restart: the activity handles uiMode changes itself.
        getSystemService(UiModeManager::class.java).setApplicationNightMode(nightMode)
        val theme = resources.getIdentifier(splashTheme, "style", packageName)
        if (theme != 0) splashScreen.setSplashScreenTheme(theme)
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, SPEECH_CHANNEL).setMethodCallHandler { call, result ->
            when (call.method) {
                "startSpeechRecognition" -> {
                    val language = call.argument<String>("language") ?: "en-US"
                    val prompt = call.argument<String>("prompt") ?: "Speak now"
                    startSpeechRecognition(language, prompt, result)
                }
                "isSpeechAvailable" -> {
                    result.success(isSpeechRecognitionAvailable())
                }
                else -> result.notImplemented()
            }
        }

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, WEAR_SYNC_CHANNEL).setMethodCallHandler { call, result ->
            when (call.method) {
                "sendConfigToWatch" -> {
                    val host = call.argument<String>("host") ?: ""
                    val port = call.argument<Int>("port") ?: 443
                    val apiKey = call.argument<String>("apiKey") ?: ""
                    sendConfigToWear(host, port, apiKey, result)
                }
                else -> result.notImplemented()
            }
        }

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, APPEARANCE_CHANNEL).setMethodCallHandler { call, result ->
            when (call.method) {
                "sdkInt" -> result.success(Build.VERSION.SDK_INT)
                "apply" -> {
                    applyAppearance(
                        call.argument<String>("mode") ?: "system",
                        call.argument<String>("splashTheme") ?: "",
                        // Dart sends colours above Int.MAX_VALUE as Long.
                        call.argument<Number>("background")?.toInt() ?: 0,
                    )
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }

        val assistantRole = AssistantRole(this)
        assistantChannel = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, ASSISTANT_CHANNEL).apply {
            setMethodCallHandler { call, result ->
                when (call.method) {
                    "takeCall" -> result.success(takeAssistantCall())
                    "state" -> result.success(assistantRole.state())
                    "openSettings" -> result.success(assistantRole.openSettings())
                    else -> result.notImplemented()
                }
            }
        }

        phoneChannel = PhoneChannel(this) { isInFront }.also {
            MethodChannel(flutterEngine.dartExecutor.binaryMessenger, PHONE_CHANNEL)
                .setMethodCallHandler(it)
        }

        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, VOICE_AUDIO_CHANNEL).setMethodCallHandler { call, result ->
            try {
                when (call.method) {
                    "isHeadsetConnected" -> result.success(isHeadsetConnected())
                    "describe" -> result.success(describeRoute())
                    "isCarConnected" -> result.success(isCarConnected())
                    "enterBluetoothCall" -> enterBluetoothCall(result)
                    "enterCommunicationMode" -> result.success(enterCommunicationMode())
                    "exitCommunicationMode" -> {
                        exitCommunicationMode()
                        result.success(true)
                    }
                    else -> result.notImplemented()
                }
            } catch (e: Exception) {
                result.error("VOICE_AUDIO_ERROR", e.message, null)
            }
        }

        // EventChannel for receiving config from phone — active when this APK runs on the watch
        EventChannel(flutterEngine.dartExecutor.binaryMessenger, CONFIG_SYNC_CHANNEL)
            .setStreamHandler(object : EventChannel.StreamHandler {
                override fun onListen(arguments: Any?, events: EventChannel.EventSink?) {
                    configEventSink = events
                }
                override fun onCancel(arguments: Any?) {
                    configEventSink = null
                }
            })
    }

    override fun onRequestPermissionsResult(
        requestCode: Int, permissions: Array<out String>, grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        phoneChannel?.onPermissionResult(requestCode, grantResults)
    }

    override fun onDestroy() {
        phoneChannel?.close()
        super.onDestroy()
    }

    /** Age of a call for the assistant in ms, or null. Only for the visible app. */
    private fun takeAssistantCall(): Long? {
        val locked = getSystemService(KeyguardManager::class.java).isKeyguardLocked
        return if (isInFront && !locked) AssistantCall.take() else null
    }

    override fun onResume() {
        isInFront = true
        // Before Flutter learns that the app is visible, so that it checks the
        // connection with the call in mind. During a cold start nobody listens
        // yet; Dart asks by itself then.
        if (AssistantCall.isWaiting) assistantChannel?.invokeMethod("called", null)
        super.onResume()
        Wearable.getMessageClient(this).addListener(messageListener)
    }

    override fun onPause() {
        isInFront = false
        super.onPause()
        Wearable.getMessageClient(this).removeListener(messageListener)
    }

    private val audioManager: AudioManager
        get() = getSystemService(Context.AUDIO_SERVICE) as AudioManager

    /**
     * Where Luna's voice plays. A connected device alone means little: a watch
     * shows up as a Bluetooth output too, while the sound comes from the phone.
     */
    private fun mediaOutputTypes(): List<Int> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val media = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .build()
            return audioManager.getAudioDevicesForAttributes(media).map { it.type }
        }
        // Call-only Bluetooth (watches, some cars) does not play media.
        return audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            .map { it.type }
            .filter { it != AudioDeviceInfo.TYPE_BLUETOOTH_SCO }
    }

    private fun describeRoute(): String {
        val am = audioManager
        val call = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            am.communicationDevice?.type
        } else null
        val connected = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).map { it.type }
        return "mode=${am.mode} call output=$call media outputs=${mediaOutputTypes()} " +
            "connected=$connected car=${isCarConnected()} echo canceller=${AcousticEchoCanceler.isAvailable()}"
    }

    /** Headphones of any kind: no echo to cancel, so no call mode is needed. */
    private fun isHeadsetConnected(): Boolean {
        val headsetTypes = mutableSetOf(
            AudioDeviceInfo.TYPE_WIRED_HEADSET,
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            headsetTypes.add(AudioDeviceInfo.TYPE_USB_HEADSET)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            headsetTypes.add(AudioDeviceInfo.TYPE_HEARING_AID)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            headsetTypes.add(AudioDeviceInfo.TYPE_BLE_HEADSET)
        }
        return mediaOutputTypes().any { it in headsetTypes }
    }

    /**
     * Call audio mode on the loudspeaker. In this mode the platform echo
     * canceller uses what the app plays as its reference, so Luna's own voice
     * is removed from the microphone and the user can talk over her.
     */
    private fun enterCommunicationMode(): Boolean {
        val am = audioManager
        am.mode = AudioManager.MODE_IN_COMMUNICATION
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val speaker = am.availableCommunicationDevices
                .firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER }
            return if (speaker != null) am.setCommunicationDevice(speaker) else false
        }
        @Suppress("DEPRECATION")
        am.isSpeakerphoneOn = true
        return true
    }

    /** Android Auto or a built-in car system, as reported by the system. */
    private fun isCarConnected(): Boolean = try {
        contentResolver.query(
            Uri.parse("content://androidx.car.app.connection"),
            arrayOf("CarConnectionState"), null, null, null,
        )?.use { it.moveToFirst() && it.getInt(0) != 0 } ?: false
    } catch (e: Exception) {
        false
    }

    // Changes whenever call mode ends, so a pending Bluetooth connection knows
    // that it is no longer wanted.
    private var callAttempt = 0

    /** Bluetooth device to talk through, or null when there is none. */
    private fun bluetoothCallDevice(): AudioDeviceInfo? {
        val wired = setOf(
            AudioDeviceInfo.TYPE_WIRED_HEADSET,
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            AudioDeviceInfo.TYPE_USB_HEADSET,
        )
        if (mediaOutputTypes().any { it in wired }) return null
        val am = audioManager
        val outputs = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        val candidates = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            am.availableCommunicationDevices
        } else {
            outputs.toList()
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            candidates.firstOrNull { it.type == AudioDeviceInfo.TYPE_BLE_HEADSET }
                ?.let { return it }
        }
        val calls = candidates.filter { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO }
        // Headphones play media too; a watch usually only takes calls.
        val media = outputs.filter { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP }
            .map { it.productName.toString() }
        calls.firstOrNull { it.productName.toString() in media }?.let { return it }
        // With Android Auto the car takes calls over Bluetooth, media does not.
        if (!isCarConnected()) return null
        return calls.firstOrNull { !it.productName.contains("watch", ignoreCase = true) }
    }

    /**
     * Talks and listens through Bluetooth headphones or the car, like a call.
     * Answers "connected", "none" (no such device) or "failed".
     */
    private fun enterBluetoothCall(result: MethodChannel.Result) {
        val am = audioManager
        val device = bluetoothCallDevice()
        if (device == null) {
            result.success("none")
            return
        }
        am.mode = AudioManager.MODE_IN_COMMUNICATION
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (!am.setCommunicationDevice(device)) {
                exitCommunicationMode()
                result.success("failed")
                return
            }
        } else {
            @Suppress("DEPRECATION")
            am.startBluetoothSco()
            @Suppress("DEPRECATION")
            am.isBluetoothScoOn = true
        }
        awaitBluetoothCall(device, ++callAttempt, 40, result)
    }

    /** The connection takes a moment; checks every 100 ms. */
    private fun awaitBluetoothCall(
        device: AudioDeviceInfo, attempt: Int, checksLeft: Int, result: MethodChannel.Result,
    ) {
        if (attempt != callAttempt) {
            result.success("failed")
        } else if (isBluetoothCallOn(device)) {
            result.success("connected")
        } else if (checksLeft == 0) {
            exitCommunicationMode()
            result.success("failed")
        } else {
            mainHandler.postDelayed(
                { awaitBluetoothCall(device, attempt, checksLeft - 1, result) }, 100)
        }
    }

    private fun isBluetoothCallOn(device: AudioDeviceInfo): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            return audioManager.communicationDevice?.id == device.id
        }
        val state = registerReceiver(
            null, IntentFilter(AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED))
        return state?.getIntExtra(AudioManager.EXTRA_SCO_AUDIO_STATE, -1) ==
            AudioManager.SCO_AUDIO_STATE_CONNECTED
    }

    private fun exitCommunicationMode() {
        callAttempt++
        val am = audioManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            am.clearCommunicationDevice()
        } else {
            @Suppress("DEPRECATION")
            am.isSpeakerphoneOn = false
            @Suppress("DEPRECATION")
            if (am.isBluetoothScoOn) {
                am.isBluetoothScoOn = false
                am.stopBluetoothSco()
            }
        }
        am.mode = AudioManager.MODE_NORMAL
    }

    private fun isSpeechRecognitionAvailable(): Boolean {
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
        val activities = packageManager.queryIntentActivities(intent, 0)
        return activities.isNotEmpty()
    }

    private fun startSpeechRecognition(language: String, prompt: String, result: MethodChannel.Result) {
        pendingResult = result

        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_LANGUAGE, language)
            putExtra(RecognizerIntent.EXTRA_PROMPT, prompt)
            putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1)
        }

        try {
            startActivityForResult(intent, SPEECH_REQUEST_CODE)
        } catch (e: Exception) {
            pendingResult?.error("SPEECH_ERROR", "Failed to start speech recognition: ${e.message}", null)
            pendingResult = null
        }
    }

    private fun sendConfigToWear(host: String, port: Int, apiKey: String, result: MethodChannel.Result) {
        val json = """{"host":"$host","port":$port,"apiKey":"$apiKey"}"""

        Wearable.getNodeClient(this).connectedNodes
            .addOnSuccessListener { nodes ->
                if (nodes.isEmpty()) {
                    mainHandler.post {
                        result.success(mapOf("success" to false, "error" to "No watch connected via Bluetooth"))
                    }
                    return@addOnSuccessListener
                }

                var pending = nodes.size
                var anySuccess = false

                for (node in nodes) {
                    Wearable.getMessageClient(this)
                        .sendMessage(node.id, "/luna/config", json.toByteArray(Charsets.UTF_8))
                        .addOnSuccessListener {
                            anySuccess = true
                            pending--
                            if (pending == 0) {
                                mainHandler.post {
                                    result.success(mapOf("success" to true))
                                }
                            }
                        }
                        .addOnFailureListener { e ->
                            pending--
                            if (pending == 0) {
                                mainHandler.post {
                                    if (anySuccess) result.success(mapOf("success" to true))
                                    else result.success(mapOf("success" to false, "error" to (e.message ?: "Send failed")))
                                }
                            }
                        }
                }
            }
            .addOnFailureListener { e ->
                mainHandler.post {
                    result.success(mapOf("success" to false, "error" to (e.message ?: "Could not get connected nodes")))
                }
            }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)

        if (requestCode == SPEECH_REQUEST_CODE) {
            when (resultCode) {
                Activity.RESULT_OK -> {
                    val results = data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
                    val spokenText = results?.firstOrNull() ?: ""
                    pendingResult?.success(mapOf("success" to true, "text" to spokenText))
                }
                Activity.RESULT_CANCELED -> {
                    pendingResult?.success(mapOf("success" to false, "text" to "", "cancelled" to true))
                }
                else -> {
                    pendingResult?.success(mapOf("success" to false, "text" to "", "error" to "Recognition failed"))
                }
            }
            pendingResult = null
        }
    }
}
