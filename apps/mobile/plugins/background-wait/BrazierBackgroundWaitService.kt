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
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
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
    activeJobs.put(job.jobId, job)?.let { previous ->
      previous.cancelled.set(true)
      previous.currentCall.getAndSet(null)?.cancel()
    }

    executor.execute {
      runWatchLoop(job)
    }
  }

  private fun runWatchLoop(job: WatchJob) {
    try {
      val request = try {
        Request.Builder().url(job.url).get().apply {
          if (job.authorization.isNotBlank()) header("Authorization", job.authorization)
        }.build()
      } catch (_: IllegalArgumentException) {
        return
      }
      val client = BrazierTlsPinning.configure(OkHttpClient.Builder(), request.url, job.pin)
        .connectTimeout(30, TimeUnit.SECONDS)
        .readTimeout(3900, TimeUnit.SECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .callTimeout(0, TimeUnit.SECONDS)
        .followRedirects(false)
        .build()
      while (!job.cancelled.get()) {
        val call = client.newCall(request)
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
