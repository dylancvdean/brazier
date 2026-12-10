package ai.brazier.mobile

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import java.net.Socket
import java.net.URL
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLEngine
import javax.net.ssl.SSLSession
import javax.net.ssl.SSLSocket
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509ExtendedTrustManager
import okhttp3.Call
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject

// Holds per-job ?wait=3600 long-poll requests while the app is backgrounded on
// Android, using pinned-cert TLS trust matching BrazierTlsPinning.kt. Posts a
// completion notification on "brazier_completions" with tap intent extras
// ("screen", "targetId"), and stops itself once all active watches finish.
class BrazierBackgroundWaitService : Service() {

  private data class WatchJob(
    val jobId: String,
    val url: String,
    val authorization: String,
    val title: String,
    val body: String,
    val screen: String?,
    val targetId: String?,
    val pin: String?,
    val cancelled: AtomicBoolean = AtomicBoolean(false),
    val currentCall: AtomicReference<Call?> = AtomicReference(null),
  )

  private val executor = Executors.newCachedThreadPool()

  override fun onCreate() {
    super.onCreate()
    instance.set(this)
    ensureNotificationChannels()
  }

  override fun onDestroy() {
    cancelAllInternal(stopService = false)
    executor.shutdownNow()
    instance.compareAndSet(this, null)
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    when (intent?.action) {
      ACTION_WATCH -> {
        val jobId = intent.getStringExtra(EXTRA_JOB_ID)?.takeIf { it.isNotBlank() } ?: "default"
        val url = intent.getStringExtra(EXTRA_URL)?.takeIf { it.isNotBlank() }
        if (url == null) {
          stopIfIdle()
          return START_NOT_STICKY
        }
        val job = WatchJob(
          jobId = jobId,
          url = url,
          authorization = intent.getStringExtra(EXTRA_AUTH) ?: "",
          title = intent.getStringExtra(EXTRA_TITLE)?.takeIf { it.isNotBlank() } ?: "Brazier",
          body = intent.getStringExtra(EXTRA_BODY) ?: "",
          screen = intent.getStringExtra(EXTRA_SCREEN)?.takeIf { it.isNotBlank() },
          targetId = intent.getStringExtra(EXTRA_TARGET_ID)?.takeIf { it.isNotBlank() },
          pin = intent.getStringExtra(EXTRA_PIN)?.takeIf { it.isNotBlank() }?.lowercase(Locale.ROOT),
        )
        startForegroundSync()
        startWatch(job)
      }
      ACTION_CANCEL -> {
        val jobId = intent.getStringExtra(EXTRA_JOB_ID)
        if (!jobId.isNullOrBlank()) cancelJobInternal(jobId) else cancelAllInternal(stopService = true)
      }
      ACTION_CANCEL_ALL -> {
        cancelAllInternal(stopService = true)
      }
      else -> {
        stopIfIdle()
      }
    }
    return START_NOT_STICKY
  }

  private fun startForegroundSync() {
    ensureNotificationChannels()
    val notification = buildForegroundNotification()
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      startForeground(
        FOREGROUND_NOTIFICATION_ID,
        notification,
        ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
      )
    } else {
      startForeground(FOREGROUND_NOTIFICATION_ID, notification)
    }
  }

  private fun startWatch(job: WatchJob) {
    // Register pin in BrazierTlsPinning as well so shared trust lookup stays up to date.
    if (!job.pin.isNullOrBlank()) {
      try {
        val parsed = URL(job.url)
        val port = if (parsed.port > 0) parsed.port else parsed.defaultPort
        if (port > 0) {
          BrazierTlsPinning.pin("${parsed.host}:$port", job.pin)
        }
      } catch (_: Exception) {
        // Invalid URL handled below when creating the request.
      }
    }

    activeJobs.put(job.jobId, job)?.let { previous ->
      previous.cancelled.set(true)
      previous.currentCall.getAndSet(null)?.cancel()
    }

    executor.execute {
      runWatchLoop(job)
    }
  }

  private fun runWatchLoop(job: WatchJob) {
    val client = buildClient(job.pin)
    try {
      while (!job.cancelled.get()) {
        val requestBuilder = Request.Builder().url(job.url).get()
        if (job.authorization.isNotBlank()) {
          requestBuilder.header("Authorization", job.authorization)
        }
        val call = client.newCall(requestBuilder.build())
        job.currentCall.set(call)
        if (job.cancelled.get()) {
          call.cancel()
          return
        }

        val response = try {
          call.execute()
        } catch (_: Exception) {
          return
        }

        val isRunning = response.use { res ->
          if (res.code != 200) return
          val text = res.body?.string() ?: return
          val json = try {
            JSONObject(text)
          } catch (_: Exception) {
            return
          }
          val active = json.opt("active")
          active != null && active != JSONObject.NULL && active != false
        }

        if (!isRunning) {
          if (!job.cancelled.get() && !BrazierBackgroundWaitState.isForeground) {
            postCompletionNotification(job)
          }
          return
        }
      }
    } finally {
      activeJobs.remove(job.jobId, job)
      stopIfIdle()
    }
  }

  private fun cancelJobInternal(jobId: String) {
    activeJobs.remove(jobId)?.let { job ->
      job.cancelled.set(true)
      job.currentCall.getAndSet(null)?.cancel()
    }
    stopIfIdle()
  }

  private fun cancelAllInternal(stopService: Boolean) {
    val snapshot = activeJobs.values.toList()
    activeJobs.clear()
    for (job in snapshot) {
      job.cancelled.set(true)
      job.currentCall.getAndSet(null)?.cancel()
    }
    if (stopService) {
      stopIfIdle()
    }
  }

  private fun stopIfIdle() {
    if (activeJobs.isEmpty()) {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
        stopForeground(STOP_FOREGROUND_REMOVE)
      } else {
        @Suppress("DEPRECATION")
        stopForeground(true)
      }
      stopSelf()
    }
  }

  private fun ensureNotificationChannels() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

    val syncChannel = NotificationChannel(
      FOREGROUND_CHANNEL_ID,
      "Background updates",
      NotificationManager.IMPORTANCE_LOW,
    ).apply {
      description = "Waits for active Brazier replies, generations, and Zot updates."
      setShowBadge(false)
    }
    manager.createNotificationChannel(syncChannel)

    val completionsChannel = NotificationChannel(
      COMPLETIONS_CHANNEL_ID,
      "Completed tasks",
      NotificationManager.IMPORTANCE_DEFAULT,
    ).apply {
      description = "Alerts when a Brazier chat reply, generation, or Zot turn finishes."
    }
    manager.createNotificationChannel(completionsChannel)
  }

  private fun buildForegroundNotification(): Notification {
    val launchIntent = packageManager.getLaunchIntentForPackage(packageName)?.apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
    }
    val pendingIntent = launchIntent?.let {
      PendingIntent.getActivity(
        this,
        FOREGROUND_NOTIFICATION_ID,
        it,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
    }
    return NotificationCompat.Builder(this, FOREGROUND_CHANNEL_ID)
      .setSmallIcon(applicationInfo.icon)
      .setContentTitle("Brazier")
      .setContentText("Waiting for your host to finish…")
      .setOngoing(true)
      .setSilent(true)
      .setPriority(NotificationCompat.PRIORITY_LOW)
      .apply { if (pendingIntent != null) setContentIntent(pendingIntent) }
      .build()
  }

  private fun postCompletionNotification(job: WatchJob) {
    ensureNotificationChannels()
    val notificationId = COMPLETION_NOTIFICATION_BASE_ID + ((job.jobId.hashCode() and 0x7fffffff) % 10000)
    val launchIntent = packageManager.getLaunchIntentForPackage(packageName)?.apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
      if (job.screen != null) putExtra(EXTRA_SCREEN, job.screen)
      if (job.targetId != null) putExtra(EXTRA_TARGET_ID, job.targetId)
      putExtra(EXTRA_JOB_ID, job.jobId)
    }
    val pendingIntent = launchIntent?.let {
      PendingIntent.getActivity(
        this,
        notificationId,
        it,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
    }
    val notification = NotificationCompat.Builder(this, COMPLETIONS_CHANNEL_ID)
      .setSmallIcon(applicationInfo.icon)
      .setContentTitle(job.title)
      .setContentText(job.body)
      .setAutoCancel(true)
      .setPriority(NotificationCompat.PRIORITY_DEFAULT)
      .setDefaults(NotificationCompat.DEFAULT_ALL)
      .apply { if (pendingIntent != null) setContentIntent(pendingIntent) }
      .build()

    val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    manager.notify(notificationId, notification)
  }

  private fun buildClient(explicitPin: String?): OkHttpClient {
    val system = systemTrustManager()
    val trustManager = WaitPinningTrustManager(system, explicitPin)
    val sslContext = SSLContext.getInstance("TLS")
    sslContext.init(null, arrayOf(trustManager), null)
    return OkHttpClient.Builder()
      .connectTimeout(30, TimeUnit.SECONDS)
      .readTimeout(3900, TimeUnit.SECONDS)
      .writeTimeout(30, TimeUnit.SECONDS)
      .callTimeout(0, TimeUnit.SECONDS)
      .sslSocketFactory(sslContext.socketFactory, trustManager)
      .hostnameVerifier(WaitPinningHostnameVerifier(explicitPin))
      .build()
  }

  private fun systemTrustManager(): X509ExtendedTrustManager {
    val factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
    factory.init(null as KeyStore?)
    return factory.trustManagers.filterIsInstance<X509ExtendedTrustManager>().first()
  }

  private class WaitPinningTrustManager(
    private val system: X509ExtendedTrustManager,
    private val explicitPin: String?,
  ) : X509ExtendedTrustManager() {
    private fun effectivePin(host: String?, port: Int): String? =
      explicitPin ?: BrazierTlsPinning.pinFor(host, port)

    private fun verifyPin(chain: Array<X509Certificate>, pin: String) {
      if (chain.isEmpty()) {
        throw CertificateException("Empty server certificate chain.")
      }
      val digest = MessageDigest.getInstance("SHA-256")
        .digest(chain[0].encoded)
        .joinToString("") { "%02x".format(it) }
      if (digest != pin) {
        throw CertificateException("The host certificate does not match the pinned Brazier certificate.")
      }
    }

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String, socket: Socket) {
      val session = (socket as? SSLSocket)?.handshakeSession
      val pin = effectivePin(session?.peerHost, session?.peerPort ?: -1)
      if (pin != null) verifyPin(chain, pin) else system.checkServerTrusted(chain, authType, socket)
    }

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String, engine: SSLEngine) {
      val pin = effectivePin(engine.peerHost, engine.peerPort)
      if (pin != null) verifyPin(chain, pin) else system.checkServerTrusted(chain, authType, engine)
    }

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
      if (explicitPin != null) verifyPin(chain, explicitPin) else system.checkServerTrusted(chain, authType)
    }

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String, socket: Socket) =
      system.checkClientTrusted(chain, authType, socket)

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String, engine: SSLEngine) =
      system.checkClientTrusted(chain, authType, engine)

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) =
      system.checkClientTrusted(chain, authType)

    override fun getAcceptedIssuers(): Array<X509Certificate> = system.acceptedIssuers
  }

  private class WaitPinningHostnameVerifier(private val explicitPin: String?) : HostnameVerifier {
    override fun verify(hostname: String, session: SSLSession): Boolean =
      explicitPin != null ||
        BrazierTlsPinning.pinFor(hostname, session.peerPort) != null ||
        HttpsURLConnection.getDefaultHostnameVerifier().verify(hostname, session)
  }

  companion object {
    const val ACTION_WATCH = "ai.brazier.mobile.action.WATCH"
    const val ACTION_CANCEL = "ai.brazier.mobile.action.CANCEL"
    const val ACTION_CANCEL_ALL = "ai.brazier.mobile.action.CANCEL_ALL"

    const val EXTRA_JOB_ID = "jobId"
    const val EXTRA_URL = "url"
    const val EXTRA_AUTH = "authorization"
    const val EXTRA_TITLE = "title"
    const val EXTRA_BODY = "body"
    const val EXTRA_SCREEN = "screen"
    const val EXTRA_TARGET_ID = "targetId"
    const val EXTRA_PIN = "pin"

    const val FOREGROUND_CHANNEL_ID = "brazier_background_wait"
    const val COMPLETIONS_CHANNEL_ID = "brazier_completions"

    private const val FOREGROUND_NOTIFICATION_ID = 41001
    private const val COMPLETION_NOTIFICATION_BASE_ID = 42000

    private val instance = AtomicReference<BrazierBackgroundWaitService?>(null)
    private val activeJobs = ConcurrentHashMap<String, WatchJob>()

    fun cancelJob(jobId: String) {
      val service = instance.get()
      if (service != null) {
        service.cancelJobInternal(jobId)
      } else {
        activeJobs.remove(jobId)?.let { job ->
          job.cancelled.set(true)
          job.currentCall.getAndSet(null)?.cancel()
        }
      }
    }

    fun cancelAll() {
      val service = instance.get()
      if (service != null) {
        service.cancelAllInternal(stopService = true)
      } else {
        val snapshot = activeJobs.values.toList()
        activeJobs.clear()
        for (job in snapshot) {
          job.cancelled.set(true)
          job.currentCall.getAndSet(null)?.cancel()
        }
      }
    }
  }
}
