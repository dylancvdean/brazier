/** Computer Use sessions belong to the paired host. The phone is only a viewer and input device. */
export const screenNames = { browser: 'Browser', android: 'Android', ios_simulator: 'iOS Simulator' } as const;
export type ScreenTarget = keyof typeof screenNames;
export type DeviceTarget = Exclude<ScreenTarget, 'browser'>;
export const screenTargets = Object.keys(screenNames) as ScreenTarget[];

/** Match the daemon's OS, regardless of which phone is connected to it. */
export function supportedScreens(supported?: string[]) {
  return supported ? screenTargets.filter(name => supported.includes(name)) : screenTargets;
}

export type Devices = {
  supported_targets?: string[];
  browser: { available: boolean; requirement?: string };
  android: {
    available: boolean; requirement?: string; emulator_hint?: string; avds: string[];
    devices: { serial: string; state: string; online: boolean; model?: string; avd_name?: string; is_emulator: boolean }[];
  };
  ios_simulator: {
    available: boolean; requirement?: string; idb_available: boolean; input_hint?: string;
    devices: { udid: string; name: string; runtime: string; state: string; booted: boolean }[];
  };
};

export function stoppedAvds(android?: Devices['android']) {
  if (!android) return [];
  const running = new Set(android.devices.filter(d => d.online).map(d => d.avd_name));
  return android.avds.filter(name => !running.has(name));
}

export type BootedDevice = { target: DeviceTarget; device: { serial?: string; udid?: string } };
export type Viewport = { width: number; height: number };
export type ScreenSession = {
  id: string; target: ScreenTarget; title?: string; device_id?: string; device_name?: string;
  viewport: Viewport; url?: string;
};
/** Distinguish cloned simulators without repeating the serial in an ADB display name. */
export function deviceLabel(session: ScreenSession, url = session.url) {
  const { device_name: name, device_id: id } = session;
  if (name && id && !name.includes(id)) {
    return name + ' · ' + (session.target === 'ios_simulator' ? id.slice(0, 8) : id);
  }
  return name || id || (url === 'about:blank' ? 'New tab' : url) || session.title || screenNames[session.target];
}

export type ScreenFrame = {
  status: string; message?: string; needs_approval?: boolean; frame_id?: string; unchanged?: boolean;
  screenshot_base64?: string; mime_type?: string; viewport?: Viewport; url?: string;
};
export type ScreenAction =
  | { type: 'left_click'; x: number; y: number }
  | { type: 'left_click_drag'; start_x: number; start_y: number; end_x: number; end_y: number }
  | { type: 'scroll'; x: number; y: number; delta_x: number; delta_y: number }
  | { type: 'keypress'; keys: string[] } | { type: 'history_back' }
  | { type: 'type'; text: string } | { type: 'visit_url'; url: string }
  | { type: 'launch_app'; command: string };

export function screenTarget(target: string): target is ScreenTarget {
  return Object.prototype.hasOwnProperty.call(screenNames, target);
}

export type ScreenLink = { target?: ScreenTarget; device?: string };

/** Opening a tool result should never start a new device. Discovery and power
 * operations do not create an agent screen. Older results can omit the target. */
export function screenLink(args: Record<string, unknown>): ScreenLink | null {
  const { action, target, device_id } = args;
  if (typeof action !== 'string' || ['list_devices', 'boot_device', 'shutdown_device'].includes(action)) return null;
  if (target != null && (typeof target !== 'string' || !screenTarget(target))) return null;
  return { target: target ?? undefined, device: typeof device_id === 'string' ? device_id.trim() || undefined : undefined };
}

export function linkedScreen(sessions: ScreenSession[], link: ScreenLink) {
  const choices = sessions.filter(s => (!link.target || link.target === s.target)
    && (!link.device || link.device === s.device_id));
  return choices.length === 1 ? choices[0] : undefined;
}

function validViewport(source?: Viewport) {
  return !!source && [source.width, source.height].every(n => Number.isFinite(n) && n > 0);
}

export function usableScreen(screen: ScreenSession) {
  return !!screen?.id && screenTarget(screen.target) && validViewport(screen.viewport);
}

export function deviceFromBoot(reply: BootedDevice, expected: DeviceTarget): string {
  const id = expected === 'android' ? reply?.device?.serial : reply?.device?.udid;
  if (reply?.target !== expected || typeof id !== 'string' || !id.trim()) throw new Error('The host did not identify the booted device. Refresh the list.');
  return id;
}

/** Screen inputs use 0…1000 independently on both axes. Ignore taps in the margins. */
export function screenPoint(x: number, y: number, box: Viewport, source: Viewport) {
  if (![box.width, box.height, source.width, source.height].every(n => Number.isFinite(n) && n > 0)
    || !Number.isFinite(x) || !Number.isFinite(y)) return null;
  const scale = Math.min(box.width / source.width, box.height / source.height);
  const width = source.width * scale, height = source.height * scale;
  const left = (box.width - width) / 2, top = (box.height - height) / 2;
  if (x < left || y < top || x > left + width || y > top + height) return null;
  return { x: Math.round((x - left) * 1000 / width), y: Math.round((y - top) * 1000 / height) };
}

type Point = { x: number; y: number };
export function gestureAction(from: Point, to: Point, box: Viewport, source: Viewport): ScreenAction | null {
  const start = screenPoint(from.x, from.y, box, source);
  const end = screenPoint(to.x, to.y, box, source);
  if (!start || !end) return null;
  return Math.hypot(from.x - to.x, from.y - to.y) < 8 ? { type: 'left_click', ...start }
    : { type: 'left_click_drag', start_x: start.x, start_y: start.y, end_x: end.x, end_y: end.y };
}

export function addressAction(target: ScreenTarget, value: string): ScreenAction | null {
  const address = value.trim();
  if (!address || /\s/.test(address)) return null;
  if (target === 'browser' || /^https?:\/\//.test(address)) {
    const url = address.includes('://') ? address : 'https://' + address;
    if (!/^https?:\/\/[^/\\]/.test(url) || url.includes('\\')) return null;
    try {
      const parsed = new URL(url);
      if (!parsed.hostname || parsed.username || parsed.password ||
          (target === 'browser' && parsed.protocol !== 'https:')) return null;
    } catch { return null; }
    return { type: 'visit_url', url };
  }
  return /^[a-zA-Z0-9_-]+(\.[a-zA-Z0-9_-]+)+$/.test(address) ? { type: 'launch_app', command: address } : null;
}

export function checkFrame(frame: ScreenFrame): ScreenFrame {
  if (frame.status !== 'ok' || frame.needs_approval) {
    throw new Error(frame.message || (frame.needs_approval ? 'This action needs approval on the host.' : 'The host refused this action.'));
  }
  if (frame.viewport && !validViewport(frame.viewport)) throw new Error('The host returned an invalid screen size.');
  return frame;
}

/** One capture in flight at a time. Back off on a static screen, resume promptly after a change.
 * An aborted response can still arrive over the React Native network bridge. */
export async function followScreen(
  capture: (signal: AbortSignal, since: string) => Promise<ScreenFrame>, signal: AbortSignal,
  display: (frame: ScreenFrame) => void,
) {
  let previous: ScreenFrame | undefined;
  let since = '';
  let interval = 450;
  while (!signal.aborted) {
    const frame = await capture(signal, since);
    if (signal.aborted) return;
    checkFrame(frame);
    if (frame.unchanged && (!since || frame.frame_id !== since)) {
      throw new Error('The screen changed unexpectedly. Resume to reconnect.');
    }
    if (!frame.unchanged && !frame.screenshot_base64) throw new Error('The host returned an empty screen.');
    // An address or orientation can change while the pixels stay identical.
    // Older hosts ignore the query and always send the full image.
    const sameImage = frame.unchanged || frame.screenshot_base64 === previous?.screenshot_base64;
    if (sameImage && previous && frame.url === previous.url &&
        frame.viewport?.width === previous.viewport?.width && frame.viewport?.height === previous.viewport?.height) {
      interval = Math.min(2400, interval + 450);
    } else {
      previous = frame.unchanged ? { ...frame, screenshot_base64: previous?.screenshot_base64,
        mime_type: frame.mime_type ?? previous?.mime_type } : frame;
      interval = 450;
      display(previous);
    }
    since = frame.frame_id ?? '';
    if (signal.aborted) return;
    await new Promise<void>(resolve => {
      const done = () => { clearTimeout(timer); signal.removeEventListener('abort', done); resolve(); };
      const timer = setTimeout(done, interval);
      signal.addEventListener('abort', done, { once: true });
    });
  }
}
