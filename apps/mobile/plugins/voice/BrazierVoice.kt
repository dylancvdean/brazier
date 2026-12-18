package ai.brazier.mobile

import android.media.*
import android.media.audiofx.AcousticEchoCanceler
import android.util.Base64
import com.facebook.react.ReactPackage
import com.facebook.react.bridge.*
import com.facebook.react.modules.core.DeviceEventManagerModule
import com.facebook.react.modules.network.OkHttpClientProvider
import com.facebook.react.uimanager.ViewManager
import okhttp3.*
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit

class BrazierVoicePackage : ReactPackage {
  override fun createNativeModules(context: ReactApplicationContext): List<NativeModule> = listOf(BrazierVoice(context))
  override fun createViewManagers(context: ReactApplicationContext): List<ViewManager<*, *>> = emptyList()
}

class BrazierVoice(private val context: ReactApplicationContext) : ReactContextBaseJavaModule(context), LifecycleEventListener {
  init { context.addLifecycleEventListener(this) }
  override fun onHostResume() {}
  override fun onHostPause() {
    owner?.let { id ->
      emit(id, "error", "Voice stopped when the app left the foreground.")
      stop(id)
    }
  }
  override fun onHostDestroy() { owner?.let { stop(it) } }
  override fun getName() = "BrazierVoice"
  @Volatile private var owner: String? = null
  private var mic: AudioRecord? = null
  private var speaker: AudioTrack? = null
  private var echo: AcousticEchoCanceler? = null
  private var socket: WebSocket? = null
  private var output = ArrayBlockingQueue<ByteArray>(64)
  private val manager = context.getSystemService(AudioManager::class.java)
  private var oldMode = AudioManager.MODE_NORMAL

  private fun emit(id: String, kind: String, data: String = "") {
    if (owner != id) return
    val body = Arguments.createMap().apply {
      putString("owner", id)
      putString("kind", kind)
      putString("data", data)
    }
    context.getJSModule(DeviceEventManagerModule.RCTDeviceEventEmitter::class.java).emit("BrazierVoice", body)
  }

  @ReactMethod fun addListener(name: String) {}
  @ReactMethod fun removeListeners(count: Int) {}

  @Synchronized @ReactMethod fun start(id: String, promise: Promise) {
    if (owner != null) { promise.reject("busy", "The microphone is in use."); return }
    val queue = ArrayBlockingQueue<ByteArray>(64)
    output = queue
    owner = id
    try {
      oldMode = manager.mode
      manager.mode = AudioManager.MODE_IN_COMMUNICATION
      val pcm = AudioFormat.ENCODING_PCM_16BIT
      val input = AudioFormat.CHANNEL_IN_MONO
      val output = AudioFormat.CHANNEL_OUT_MONO
      val record = AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, 16000, input, pcm,
        maxOf(8192, AudioRecord.getMinBufferSize(16000, input, pcm)))
      mic = record
      if (AcousticEchoCanceler.isAvailable()) {
        echo = AcousticEchoCanceler.create(record.audioSessionId)?.apply { enabled = true }
      }
      val track = AudioTrack.Builder()
        .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
          .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
        .setAudioFormat(AudioFormat.Builder().setEncoding(pcm).setSampleRate(44100).setChannelMask(output).build())
        .setBufferSizeInBytes(maxOf(8820, AudioTrack.getMinBufferSize(44100, output, pcm))).build()
      speaker = track
      track.play()
      record.startRecording()
      check(record.recordingState == AudioRecord.RECORDSTATE_RECORDING)
      Thread {
        try {
          val bytes = ByteArray(1280)
          while (owner == id) {
            val n = record.read(bytes, 0, bytes.size)
            check(n > 0)
            emit(id, "pcm", Base64.encodeToString(bytes, 0, n, Base64.NO_WRAP))
          }
        } catch (e: Exception) { emit(id, "error", "Microphone disconnected.") }
        finally { record.release() }
      }.start()
      Thread {
        try {
          while (owner == id) {
            val bytes = queue.poll(100, TimeUnit.MILLISECONDS) ?: continue
            if (owner == id) track.write(bytes, 0, bytes.size)
          }
        } catch (e: Exception) { emit(id, "error", "Audio playback stopped.") }
        finally { track.release() }
      }.start()
      promise.resolve(true)
    } catch (e: Exception) {
      mic?.release()
      speaker?.release()
      mic = null
      speaker = null
      stop(id)
      promise.reject("audio", "Could not start audio.", e)
    }
  }

  @Synchronized @ReactMethod fun connect(id: String, url: String, ticket: String) {
    if (owner != id) return
    val client = OkHttpClientProvider.createClient(context).newBuilder()
      .followRedirects(false).followSslRedirects(false).readTimeout(0, TimeUnit.SECONDS).build()
    socket = client.newWebSocket(Request.Builder().url(url).header("Sec-WebSocket-Protocol", ticket).build(),
      object : WebSocketListener() {
        override fun onOpen(ws: WebSocket, response: Response) {
          if (response.header("Sec-WebSocket-Protocol") == ticket) emit(id, "open")
          else { ws.cancel(); emit(id, "error", "Invalid voice handshake.") }
        }
        override fun onMessage(ws: WebSocket, text: String) = emit(id, "message", text)
        override fun onFailure(ws: WebSocket, t: Throwable, response: Response?) = emit(id, "error", "Voice disconnected.")
        override fun onClosing(ws: WebSocket, code: Int, reason: String) = emit(id, "error", "Voice session ended.")
      })
  }
  @ReactMethod fun send(id: String, text: String) {
    if (owner == id && socket?.send(text) != true) emit(id, "error", "Could not send voice data.")
  }
  @ReactMethod fun play(id: String, audio: String) {
    if (owner == id) runCatching { output.offer(Base64.decode(audio, Base64.DEFAULT)) }
  }
  @Synchronized @ReactMethod fun flush(id: String) {
    if (owner != id) return
    output.clear()
    speaker?.apply { pause(); flush(); play() }
  }
  @Synchronized @ReactMethod fun stop(id: String) {
    if (owner != id) return
    owner = null
    socket?.cancel()
    socket = null
    echo?.release()
    echo = null
    runCatching { mic?.stop() }
    mic = null
    runCatching { speaker?.pause(); speaker?.flush() }
    speaker = null
    output.clear()
    manager.mode = oldMode
  }
  override fun invalidate() {
    context.removeLifecycleEventListener(this)
    owner?.let { stop(it) }
    super.invalidate()
  }
}
