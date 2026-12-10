import { NativeEventEmitter, NativeModules, type NativeModule } from 'react-native';
import {
  createBackgroundWait,
  NOTIFICATION_TAP_EVENT,
  type NotificationScreen,
  type NotificationTarget,
  type WaitNativeModule,
  type Watch,
} from './backgroundWaitCore.ts';

export type { NotificationScreen, NotificationTarget, Watch };

// Supported on both iOS (background URLSession) and Android (Foreground Service).
// Gracefully no-ops when the native module is absent (e.g., Expo Go or tests).
const native = (): WaitNativeModule | undefined =>
  NativeModules.BrazierBackgroundWait as WaitNativeModule | undefined;

const controller = createBackgroundWait(native, (listener) => {
  const mod = NativeModules.BrazierBackgroundWait as NativeModule | undefined;
  if (!mod) return () => undefined;
  const emitter = new NativeEventEmitter(mod);
  const subscription = emitter.addListener(NOTIFICATION_TAP_EVENT, listener);
  return () => subscription.remove();
});

/** Enables or disables completion notifications based on the user's preference. */
export const setCompletionNotificationsEnabled = controller.setCompletionNotificationsEnabled;
export const isCompletionNotificationsEnabled = controller.isCompletionNotificationsEnabled;

/** Call when a host job starts, while the app can still show the permission prompt. */
export const allowCompletionNotice = controller.allowCompletionNotice;

/**
 * Call as the app leaves the foreground with a host job running. Keeps a keyed watch open while the app is
 * backgrounded and posts a completion notification with deep-link metadata when the job ends.
 */
export const noticeWhenDone = controller.noticeWhenDone;

/** Call when the app returns to the foreground or the watched job ends. */
export const cancelCompletionNotice = controller.cancelCompletionNotice;

/** Cancels every active background completion watch. */
export const cancelAllCompletionNotices = controller.cancelAllCompletionNotices;

/** Consumes any notification tap captured before JS listeners attached (e.g., cold launch). */
export const consumePendingNotificationTap = controller.consumePendingNotificationTap;

/** Subscribes to notification taps while the app is running. */
export const onNotificationTap = controller.onNotificationTap;
