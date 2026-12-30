package ai.brazier.mobile

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.facebook.react.ReactPackage
import com.facebook.react.bridge.ActivityEventListener
import com.facebook.react.bridge.Arguments
import com.facebook.react.bridge.LifecycleEventListener
import com.facebook.react.bridge.NativeModule
import com.facebook.react.bridge.Promise
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.ReactContextBaseJavaModule
import com.facebook.react.bridge.ReactMethod
import com.facebook.react.bridge.WritableMap
import com.facebook.react.modules.core.DeviceEventManagerModule
import com.facebook.react.modules.core.PermissionAwareActivity
import com.facebook.react.modules.core.PermissionListener
import com.facebook.react.uimanager.ViewManager
import java.net.URL
import java.util.concurrent.atomic.AtomicInteger

object BrazierBackgroundWaitState {
  @Volatile
  var isForeground: Boolean = true

  @Volatile
  var pendingTap: Pair<String, String?>? = null

  fun extractTap(intent: Intent?): Pair<String, String?>? {
    val screen = intent?.getStringExtra(BrazierBackgroundWaitService.EXTRA_SCREEN)?.takeIf { it.isNotBlank() }
      ?: return null
    val targetId = intent.getStringExtra(BrazierBackgroundWaitService.EXTRA_TARGET_ID)?.takeIf { it.isNotBlank() }
    intent.removeExtra(BrazierBackgroundWaitService.EXTRA_SCREEN)
    intent.removeExtra(BrazierBackgroundWaitService.EXTRA_TARGET_ID)
    return Pair(screen, targetId)
  }
}

class BrazierBackgroundWaitModule(
  private val reactContext: ReactApplicationContext,
) : ReactContextBaseJavaModule(reactContext), ActivityEventListener, LifecycleEventListener {

  private val listenerCount = AtomicInteger(0)

  init {
    reactContext.addActivityEventListener(this)
    reactContext.addLifecycleEventListener(this)
    BrazierBackgroundWaitState.extractTap(reactContext.currentActivity?.intent)?.let {
      BrazierBackgroundWaitState.pendingTap = it
    }
  }

  override fun getName(): String = "BrazierBackgroundWait"

  override fun onActivityResult(activity: Activity, requestCode: Int, resultCode: Int, data: Intent?) {
    // No-op
  }

  override fun onNewIntent(intent: Intent) {
    val tap = BrazierBackgroundWaitState.extractTap(intent) ?: return
    if (listenerCount.get() > 0 && reactContext.hasActiveReactInstance()) {
      emitTap(tap.first, tap.second)
    } else {
      BrazierBackgroundWaitState.pendingTap = tap
    }
  }

  override fun onHostResume() {
    BrazierBackgroundWaitState.isForeground = true
    BrazierBackgroundWaitState.extractTap(reactContext.currentActivity?.intent)?.let { tap ->
      if (listenerCount.get() > 0 && reactContext.hasActiveReactInstance()) {
        emitTap(tap.first, tap.second)
      } else {
        BrazierBackgroundWaitState.pendingTap = tap
      }
    }
  }

  override fun onHostPause() {
    BrazierBackgroundWaitState.isForeground = false
  }

  override fun onHostDestroy() {
    // Active watches continue in BrazierBackgroundWaitService until cancelled or finished.
  }

  private fun emitTap(screen: String, targetId: String?) {
    val map: WritableMap = Arguments.createMap().apply {
      putString("screen", screen)
      if (!targetId.isNullOrBlank()) putString("targetId", targetId)
    }
    reactContext
      .getJSModule(DeviceEventManagerModule.RCTDeviceEventEmitter::class.java)
      .emit(NOTIFICATION_TAP_EVENT, map)
  }

  @ReactMethod
  fun addListener(eventName: String) {
    if (eventName == NOTIFICATION_TAP_EVENT) {
      listenerCount.incrementAndGet()
    }
  }

  @ReactMethod
  fun removeListeners(count: Int) {
    listenerCount.updateAndGet { current -> maxOf(0, current - count) }
  }

  @ReactMethod
  fun prepare(promise: Promise) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
      promise.resolve(NotificationManagerCompat.from(reactContext).areNotificationsEnabled())
      return
    }
    if (ContextCompat.checkSelfPermission(reactContext, Manifest.permission.POST_NOTIFICATIONS) ==
      PackageManager.PERMISSION_GRANTED
    ) {
      promise.resolve(true)
      return
    }
    val activity = reactContext.currentActivity as? PermissionAwareActivity
    if (activity == null) {
      // No decision was made. Retry when the app next has an activity.
      promise.reject("not_foreground", "Open Brazier to allow notifications.")
      return
    }
    activity.requestPermissions(
      arrayOf(Manifest.permission.POST_NOTIFICATIONS),
      PERMISSION_REQUEST_CODE,
      PermissionListener { requestCode, _, grantResults ->
        if (requestCode != PERMISSION_REQUEST_CODE) return@PermissionListener false
        val granted = grantResults.isNotEmpty() && grantResults[0] == PackageManager.PERMISSION_GRANTED
        promise.resolve(granted)
        true
      },
    )
  }

  @ReactMethod
  fun wait(
    jobId: String,
    url: String,
    authorization: String,
    title: String,
    body: String,
    screen: String?,
    targetId: String?,
    pin: String?,
    promise: Promise,
  ) {
    try {
      URL(url)
    } catch (_: Exception) {
      promise.reject("invalid_url", "The host address is not valid.")
      return
    }
    val intent = Intent(reactContext, BrazierBackgroundWaitService::class.java).apply {
      action = BrazierBackgroundWaitService.ACTION_WATCH
      putExtra(BrazierBackgroundWaitService.EXTRA_JOB_ID, jobId)
      putExtra(BrazierBackgroundWaitService.EXTRA_URL, url)
      putExtra(BrazierBackgroundWaitService.EXTRA_AUTH, authorization)
      putExtra(BrazierBackgroundWaitService.EXTRA_TITLE, title)
      putExtra(BrazierBackgroundWaitService.EXTRA_BODY, body)
      if (!screen.isNullOrBlank()) putExtra(BrazierBackgroundWaitService.EXTRA_SCREEN, screen)
      if (!targetId.isNullOrBlank()) putExtra(BrazierBackgroundWaitService.EXTRA_TARGET_ID, targetId)
      if (!pin.isNullOrBlank()) putExtra(BrazierBackgroundWaitService.EXTRA_PIN, pin)
    }
    try {
      ContextCompat.startForegroundService(reactContext, intent)
      promise.resolve(null)
    } catch (error: Exception) {
      promise.reject("service_start_failed", error.message, error)
    }
  }

  @ReactMethod
  fun cancel(jobId: String, promise: Promise) {
    if (jobId.isBlank()) {
      BrazierBackgroundWaitService.cancelAll()
    } else {
      BrazierBackgroundWaitService.cancelJob(jobId)
    }
    promise.resolve(null)
  }

  @ReactMethod
  fun cancelAll(promise: Promise) {
    BrazierBackgroundWaitService.cancelAll()
    promise.resolve(null)
  }

  @ReactMethod
  fun consumePendingNotificationTap(promise: Promise) {
    val tap = BrazierBackgroundWaitState.pendingTap
      ?: BrazierBackgroundWaitState.extractTap(reactContext.currentActivity?.intent)
    BrazierBackgroundWaitState.pendingTap = null
    if (tap == null) {
      promise.resolve(null)
      return
    }
    val map = Arguments.createMap().apply {
      putString("screen", tap.first)
      if (!tap.second.isNullOrBlank()) putString("targetId", tap.second)
    }
    promise.resolve(map)
  }

  companion object {
    private const val NOTIFICATION_TAP_EVENT = "BrazierBackgroundWaitNotificationTap"
    private const val PERMISSION_REQUEST_CODE = 41002
  }
}

class BrazierBackgroundWaitPackage : ReactPackage {
  override fun createNativeModules(context: ReactApplicationContext): List<NativeModule> =
    listOf(BrazierBackgroundWaitModule(context))

  override fun createViewManagers(context: ReactApplicationContext): List<ViewManager<*, *>> = emptyList()
}
