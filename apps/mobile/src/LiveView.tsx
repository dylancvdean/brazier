import { ArrowLeft, Maximize2, Minimize2, Monitor, Pause, Play, Power, RotateCw, Smartphone } from 'lucide-react-native';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Alert, AppState, Image, Keyboard, ScrollView, StyleSheet, Text, View, useWindowDimensions } from 'react-native';
import { DaemonError } from './api.ts';
import {
  addressAction, deviceLabel, followScreen, gestureAction, linkedScreen, screenNames, screenPoint, stoppedAvds, supportedScreens,
  type Devices, type DeviceTarget, type ScreenAction, type ScreenFrame, type ScreenLink, type ScreenSession, type ScreenTarget,
} from './agent/computer.ts';
import type { AgentApi } from './agent/rest.ts';
import { useTheme } from './theme.ts';
import {
  Action, Badge, Busy, dragDismiss, ErrorText, errorText, Group, IconButton, Row, Segmented, Sheet, TextInput, useStyles,
} from './ui.tsx';

type Props = {
  api: AgentApi; hostName: string; task?: string; onClose: () => void; onUnauthorized: (cause: unknown) => void;
  supported?: string[]; initialScreen?: ScreenLink;
};
type Screen = { session: ScreenSession; agent: boolean };

function hostError(cause: unknown, onUnauthorized: Props['onUnauthorized'], viewing = false) {
  if (cause instanceof DaemonError) {
    if (cause.status === 401) onUnauthorized(cause);
    if (cause.status === 403 && /remote computer use is off/i.test(cause.message)) {
      return 'Ask the host owner to enable “Computer use from paired devices” for your account, then ' + (viewing ? 'resume.' : 'refresh.');
    }
    if (cause.status === 404 || cause.status === 405) return 'This screen is unavailable. Refresh the list or update Brazier on the host.';
  }
  return errorText(cause);
}

/** A temporary screen belongs to this sheet. Attaching to an agent leaves its session alive on close. */
export function LiveView({ api, hostName, task, supported, initialScreen, onClose, onUnauthorized }: Props) {
  const styles = useStyles();
  const [active, setActive] = useState(AppState.currentState === 'active');
  const [devices, setDevices] = useState<Devices | null>(null);
  const [sessions, setSessions] = useState<ScreenSession[]>([]);
  const [expanded, setExpanded] = useState(false);
  const [screen, setScreen] = useState<Screen | null>(null);
  const shortcut = useRef(initialScreen);
  const [preferred, setTarget] = useState<ScreenTarget>(initialScreen?.target ?? 'browser');
  const choices = supportedScreens(devices?.supported_targets ?? supported);
  const target = choices.includes(preferred) ? preferred : choices[0] ?? 'android';
  const [busy, setBusy] = useState('');
  const [looking, setLooking] = useState(false);
  const [error, setError] = useState('');
  const [lookupError, setLookupError] = useState('');
  const [refresh, setRefresh] = useState(0);
  const pending = useRef<AbortController | null>(null);
  const owned = useRef<string | null>(null);
  const report = useRef(onUnauthorized);
  report.current = onUnauthorized;

  const release = () => {
    pending.current?.abort();
    pending.current = null;
    const id = owned.current;
    owned.current = null;
    if (id) void api.closeScreen(id).catch(() => undefined);
  };
  useEffect(() => {
    const sub = AppState.addEventListener('change', state => setActive(state === 'active'));
    return () => { sub.remove(); release(); };
  }, [api]);

  // A task simulator can open before discovery finishes. Keep that lookup
  // alive so idb availability can arrive while the user is watching.
  const discover = !screen || (screen.agent && screen.session.target === 'ios_simulator');
  useEffect(() => {
    // Device discovery can be slow even when the agent already has a screen.
    // Allow opening each list as soon as it arrives. Never cancel a boot on resume.
    if (!discover || !active || busy) return;
    const request = new AbortController();
    const { signal } = request;
    setLooking(true);
    setSessions([]);
    setDevices(null);
    // Refreshing the device list after a failed boot must leave its error visible.
    setLookupError('');
    const failed = (cause: unknown) => {
      if (!signal.aborted) setLookupError(hostError(cause, report.current));
    };
    void Promise.all([
      api.devices(signal).then(list => { if (!signal.aborted) setDevices(list); }, failed),
      task ? api.agentScreens(task, signal).then(list => {
        if (signal.aborted) return;
        setSessions(list);
        const session = shortcut.current && linkedScreen(list, shortcut.current);
        shortcut.current = undefined;
        if (session) setScreen({ session, agent: true });
      }, failed) : null,
    ]).finally(() => {
      if (!signal.aborted) setLooking(false);
    });
    return () => request.abort();
  }, [active, api, task, discover, refresh, busy]);

  function operation(label: string, work: (signal: AbortSignal) => Promise<void>) {
    if (pending.current || !active) return;
    shortcut.current = undefined;
    const request = new AbortController();
    pending.current = request;
    setBusy(label);
    setError('');
    void work(request.signal).catch(cause => {
      if (!request.signal.aborted) setError(hostError(cause, report.current));
    }).finally(() => {
      if (pending.current === request) { pending.current = null; setBusy(''); }
    });
  }

  function open(target: ScreenTarget, id?: string, boot = false) {
    operation(boot ? 'Starting device on ' + hostName + '…' : 'Connecting…', async signal => {
      const selected = boot && target !== 'browser' && id ? await api.boot(target, id, signal) : id;
      if (signal.aborted) return;
      // Let creation return the temporary ID even if the sheet closes mid-request.
      const session = await api.createScreen(target, selected);
      if (signal.aborted) { await api.closeScreen(session.id); return; }
      owned.current = session.id;
      setScreen({ session, agent: false });
    });
  }

  function shutdown(target: DeviceTarget, id: string, name: string) {
    Alert.alert('Shut down ' + name + '?', 'This stops every session using ' + id + ' on ' + hostName + '.', [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Shut down', style: 'destructive', onPress: () => operation('Shutting down…', async signal => {
        await api.shutdown(target, id, signal);
      }) },
    ]);
  }

  const disabled = !!busy || !active;
  const android = devices?.android;
  const avds = stoppedAvds(android);
  const ios = devices?.ios_simulator;
  const selected = devices?.[target];
  const stopButton = (target: DeviceTarget, id: string, name: string) =>
    <IconButton icon={Power} label={'Shut down ' + name} disabled={disabled} onPress={() => shutdown(target, id, name)} />;
  return <Sheet visible title="Live View" expanded={expanded} onClose={expanded ? () => setExpanded(false) : onClose}>
    {screen ? <ScreenViewer api={api} screen={screen} hostName={hostName} active={active}
      expanded={expanded} setExpanded={setExpanded}
      inputHint={screen.session.target === 'ios_simulator' && ios?.idb_available === false
        ? ios.input_hint || 'Install idb on the Mac for touch and typing.' : undefined}
      onUnauthorized={onUnauthorized} back={() => { release(); setScreen(null); setRefresh(n => n + 1); }} />
      : <ScrollView contentContainerStyle={styles.sheetBody} keyboardShouldPersistTaps="handled">
        <View style={styles.row}>
          <Text style={[styles.listText, styles.flex]} numberOfLines={2}>{hostName}</Text>
          <IconButton icon={RotateCw} label="Refresh screens" disabled={disabled} onPress={() => {
            setError(''); setDevices(null); setSessions([]); setRefresh(n => n + 1);
          }} />
        </View>
        {busy || looking ? <Busy inline label={busy || 'Looking for screens…'} /> : null}
        {error || lookupError ? <ErrorText message={error || lookupError} /> : null}
        {sessions.length ? <Group title="This task" footer="Watch the agent’s screen or take control. Closing Live View leaves the agent running.">
          {sessions.map(session => <Row key={session.id} title={screenNames[session.target]} detail={deviceLabel(session)}
            icon={session.target === 'browser' ? Monitor : Smartphone} disabled={disabled}
            onPress={() => { setError(''); setScreen({ session, agent: true }); }} />)}
        </Group> : null}
        <Text accessibilityRole="header" style={styles.section}>Open a temporary screen</Text>
        {choices.length > 1 ? <Segmented<ScreenTarget> label="Screen type" value={target} disabled={disabled} onChange={value => { shortcut.current = undefined; setTarget(value); }}
          options={choices.map(name => [name, name === 'ios_simulator' ? 'iOS' : screenNames[name]] as const)} />
          : <Text style={styles.listText}>{screenNames[target]}</Text>}
        {selected?.available === false ? <Text style={styles.listMeta}>{selected.requirement || 'Unavailable on this host.'}</Text> : null}
        {devices && target === 'browser' && selected?.available ?
          <Action label="Start browser" icon={Monitor} disabled={disabled} onPress={() => open('browser')} /> : null}
        {target === 'android' && android ? <>
          {android.devices.length ? <Group title="Connected to the host">
            {android.devices.map(d => {
              const name = d.avd_name || d.model?.replaceAll('_', ' ') || d.serial;
              return <View key={d.serial} style={styles.inline}>
                <View style={styles.flex}><Row title={name} icon={Smartphone}
                  detail={d.serial + (d.online ? '' : ' · ' + d.state)} disabled={disabled || !d.online}
                  onPress={() => open('android', d.serial)} /></View>
                {d.is_emulator && d.online ? stopButton('android', d.serial, name) : null}
              </View>;
            })}
          </Group> : null}
          {avds.length ? <Group title="Android virtual devices">
            {avds.map(name => <Row key={name} title={name} detail="Start and connect" icon={Play}
              disabled={disabled || !android.available} onPress={() => open('android', name, true)} />)}
          </Group> : null}
          {android.emulator_hint ? <Text style={styles.listMeta}>{android.emulator_hint}</Text> : null}
          {!android.devices.length && !android.avds.length && android.available ?
            <Text style={styles.listMeta}>Create a virtual device in Android Studio or authorize a USB debugging connection on the host.</Text> : null}
        </> : null}
        {target === 'ios_simulator' && ios?.available ? <>
          {ios.input_hint ? <Text style={styles.listMeta}>{ios.input_hint}</Text> : null}
          {ios.devices.length ? <Group title="iOS Simulators">
            {ios.devices.map(d => <View key={d.udid} style={styles.inline}>
              <View style={styles.flex}><Row title={d.name} detail={d.runtime + ' · ' + d.udid.slice(0, 8) + (d.booted ? ' · Running' : ' · Start and connect')}
                icon={d.booted ? Smartphone : Play} disabled={disabled} onPress={() => open('ios_simulator', d.udid, !d.booted)} /></View>
              {d.booted ? stopButton('ios_simulator', d.udid, d.name) : null}
            </View>)}
          </Group> : <Text style={styles.listMeta}>Install an iOS runtime in Xcode on the Mac host.</Text>}
        </> : null}
        <Text style={styles.listMeta}>Temporary screens close when you leave this view. Devices stay on until you shut them down.</Text>
      </ScrollView>}
  </Sheet>;
}

/** Android clears an Image while it decodes a replacement. Keep the last decoded
 * frame underneath until the next one loads. Unmount both on disconnect or rotation. */
function ScreenImage({ source, failed }: { source: { uri: string }; failed: () => void }) {
  const [shown, setShown] = useState<{ source: { uri: string }; slot: number } | null>(null);
  const slot = shown?.slot === 0 ? 1 : 0;
  return <View pointerEvents="none" style={StyleSheet.absoluteFill}>
    {shown ? <Image key={shown.slot} source={shown.source} resizeMode="contain" fadeDuration={0}
      style={StyleSheet.absoluteFill} /> : null}
    {shown?.source !== source ? <Image key={slot} source={source} resizeMode="contain" fadeDuration={0}
      style={StyleSheet.absoluteFill} onLoad={() => setShown({ source, slot })} onError={failed} /> : null}
  </View>;
}

function ScreenViewer({ api, screen: { session, agent }, hostName, active, inputHint, back, onUnauthorized, expanded, setExpanded }: {
  api: AgentApi; screen: Screen; hostName: string; active: boolean; inputHint?: string;
  back: () => void; onUnauthorized: Props['onUnauthorized'];
  expanded: boolean; setExpanded: (value: boolean) => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const { height, width } = useWindowDimensions();
  const [frame, setFrame] = useState<ScreenFrame | null>(null);
  const [paused, setPaused] = useState(false);
  const [control, setControl] = useState(!agent);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState('');
  const [address, setAddress] = useState('');
  const [text, setText] = useState('');
  const scrollView = useRef<ScrollView>(null);
  const capture = useRef<AbortController | null>(null);
  const action = useRef<AbortController | null>(null);
  const foreground = useRef(active);
  foreground.current = active;
  const box = useRef({ width: 0, height: 0 });
  const drag = useRef<{ x: number; y: number; width: number; height: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const report = useRef(onUnauthorized);
  report.current = onUnauthorized;
  const browser = session.target === 'browser';
  const source = frame?.viewport ?? session.viewport;
  const blankTab = browser && (frame?.url ?? session.url) === 'about:blank';
  const input = !!frame && control && !paused && active && !sending;
  const touch = input && !inputHint;

  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    if (!error) return;
    Keyboard.dismiss();
    setExpanded(false);
    scrollView.current?.scrollTo({ y: 0, animated: false });
  }, [error, setExpanded]);
  useEffect(() => {
    drag.current = null;
    setDragging(false);
  }, [expanded, touch]);
  useEffect(() => {
    if (!active) {
      setFrame(null);
      setControl(!agent);
    }
    if (!active || paused || sending) return;
    const reader = new AbortController();
    capture.current = reader;
    void followScreen((signal, since) => api.preview(session.id, signal, since), reader.signal, setFrame).catch(cause => {
      if (reader.signal.aborted) return;
      setFrame(null);
      setControl(!agent);
      setPaused(true);
      setError(hostError(cause, report.current, true));
    });
    return () => reader.abort();
  }, [api, session.id, agent, active, paused, sending]);

  async function send(command: ScreenAction, done?: () => void) {
    if (action.current || !input) return;
    capture.current?.abort();
    const request = new AbortController();
    action.current = request;
    setSending(true);
    setError('');
    try {
      const result = await api.interact(session.id, command, request.signal);
      if (!request.signal.aborted) {
        // A backgrounded action may finish after returning to the app.
        // A fresh preview restarts when sending clears.
        setFrame(foreground.current && result.screenshot_base64 ? result : null);
        if (!result.screenshot_base64 && result.message) setError(result.message);
        done?.();
      }
    } catch (cause) {
      // Never retry input. A connection can drop after the device has acted.
      if (!request.signal.aborted) {
        setFrame(null);
        if (cause instanceof DaemonError && [401, 403, 404].includes(cause.status ?? 0)) {
          setControl(!agent);
          setPaused(true);
        }
        setError(hostError(cause, report.current, true));
      }
    } finally {
      if (!request.signal.aborted) { action.current = null; setSending(false); }
    }
  }

  const submitAddress = () => {
    const command = addressAction(session.target, address);
    if (command) void send(command, () => setAddress(''));
    else setError(browser ? 'Enter an HTTPS address.' : 'Enter an app identifier or a full web address.');
  };
  const image = useMemo(() => frame?.screenshot_base64
    ? { uri: 'data:' + (frame.mime_type === 'image/jpeg' ? 'image/jpeg' : 'image/png') + ';base64,' + frame.screenshot_base64 }
    : null, [frame?.mime_type, frame?.screenshot_base64]);
  const key = (label: string, name = label) => <Action small quiet label={label} disabled={!touch}
    onPress={() => void send({ type: 'keypress', keys: [name] })} />;
  const scroll = (direction: number) => void send({ type: 'scroll', x: 500, y: 500, delta_x: 0, delta_y: direction * 420 });
  const endDrag = () => { drag.current = null; setDragging(false); };

  const togglePause = () => {
    setError('');
    setControl(!agent);
    if (paused) setFrame(null);
    setPaused(!paused);
  };
  const status = <Badge label={paused ? 'Paused' : sending ? 'Sending…' : frame ? 'Live' : 'Connecting'}
    tone={frame && !paused && !sending ? 'success' : 'plain'} />;
  const mode = agent ? <Segmented label="Screen interaction" value={control ? 'control' : 'watch'}
    options={[['watch', 'Watch'], ['control', 'Control']]} onChange={value => setControl(value === 'control')}
    disabled={!active || paused || !frame || (sending && !control)} /> : null;
  const toolbar = <View style={styles.inline}>
    {expanded
      ? <IconButton label="Exit full screen" icon={Minimize2} onPress={() => setExpanded(false)} />
      : <IconButton label="Back to screens" icon={ArrowLeft} onPress={back} />}
    <View style={styles.flex}>
      <Text style={styles.listText} numberOfLines={1} ellipsizeMode="middle">{deviceLabel(session, frame?.url)}</Text>
      <Text style={styles.listMeta} numberOfLines={1}>{screenNames[session.target]} · {hostName}</Text>
    </View>
    {expanded ? status : <IconButton label="Full screen" icon={Maximize2} disabled={!frame || !!error}
      onPress={() => { Keyboard.dismiss(); setExpanded(true); }} />}
    <IconButton label={paused ? 'Resume screen' : 'Pause screen'} icon={paused ? Play : Pause}
      disabled={!active || sending} onPress={togglePause} />
  </View>;
  const addressBar = control ? <View style={styles.inline}>
    <TextInput style={[styles.input, styles.flex]} accessibilityLabel={browser ? 'Web address' : 'App ID or web address'}
      placeholder={browser ? 'https://example.com' : 'App ID or URL'} autoCapitalize="none" autoCorrect={false}
      value={address} onChangeText={setAddress} editable={input} onSubmitEditing={submitAddress} />
    <Action label="Open" small disabled={!input || !address.trim()} onPress={submitAddress} />
  </View> : null;
  const preview = paused && !frame
    ? <Action label="Resume screen" icon={Play} disabled={!active} onPress={togglePause} />
    : <View accessible accessibilityRole="image" accessibilityLabel={'Live screen on ' + hostName}
      style={[expanded ? styles.flex : { height: Math.max(180, Math.min(height * 0.45, (Math.min(width, 640) - 32) * source.height / source.width)) },
        { backgroundColor: palette.raised, borderRadius: 12, borderWidth: 1, borderColor: palette.line, overflow: 'hidden', justifyContent: 'center' }]}
      onLayout={event => { box.current = event.nativeEvent.layout; endDrag(); }}
      onStartShouldSetResponder={({ nativeEvent: event }) => touch && event.touches.length === 1 &&
        !!screenPoint(event.locationX, event.locationY, box.current, source)}
      onResponderGrant={event => {
        drag.current = { x: event.nativeEvent.locationX, y: event.nativeEvent.locationY, ...source };
        setDragging(true);
      }}
      onResponderMove={event => { if (event.nativeEvent.touches.length !== 1) endDrag(); }}
      onResponderTerminationRequest={() => false}
      onResponderTerminate={endDrag}
      onResponderRelease={event => {
        const from = drag.current;
        endDrag();
        if (!from || !touch || from.width !== source.width || from.height !== source.height) return;
        const to = { x: event.nativeEvent.locationX, y: event.nativeEvent.locationY };
        const command = gestureAction(from, to, box.current, source);
        if (command) void send(command);
      }}>
      {image && active && blankTab ? <View pointerEvents="none" style={{ padding: 18, alignItems: 'center', gap: 6 }}>
        <Monitor size={24} color={palette.muted} />
        <Text style={styles.emptyText}>{expanded ? 'Exit full screen to open a web address.' : control ? 'Enter a web address above to open a page.'
          : 'The browser has a blank tab. Switch to Control to open a page.'}</Text>
      </View> : image && active ? <ScreenImage key={source.width + 'x' + source.height} source={image} failed={() => {
        capture.current?.abort();
        setFrame(null);
        setControl(!agent);
        setPaused(true);
        setError('Could not display the image from the host. Resume to try again.');
      }} /> : paused ? null : <Busy inline label="Connecting to screen…" />}
    </View>;

  if (expanded) return <View style={[styles.flex, { padding: 6, gap: 8 }]}>
    {toolbar}
    {preview}
    {mode}
  </View>;
  return <ScrollView ref={scrollView} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}
    scrollEnabled={!dragging} contentContainerStyle={styles.sheetBody}>
    {toolbar}
    {mode}
    {error ? <ErrorText message={error} /> : null}
    {browser ? addressBar : null}
    {preview}
    <View style={styles.inline}>
      {status}
      <Text style={[styles.listMeta, styles.flex]}>{paused ? 'Resume to update the screen.'
        : !control ? 'Watch only. Switch to Control to send input.'
        : inputHint || (agent ? 'Your input and the agent share this screen.' : 'Tap or drag on the screen to control it.')}</Text>
    </View>
    {!browser ? addressBar : null}
    {control ? <>
      {!inputHint ? <View style={[styles.row, { flexWrap: 'wrap', gap: 8 }]}>
        {browser ? <>
          <Action small quiet label="Back" disabled={!touch} onPress={() => void send({ type: 'history_back' })} />
          <Action small quiet label="Scroll up" disabled={!touch} onPress={() => scroll(-1)} />
          <Action small quiet label="Scroll down" disabled={!touch} onPress={() => scroll(1)} />
        </> : <>{key('Home')}{session.target === 'android' ? <>{key('Back')}{key('Recents')}</> : null}</>}
        {key('Enter')}{key('Delete', 'Backspace')}
      </View> : null}
      {agent ? <Text style={styles.listMeta}>Input is recorded in the task’s computer history. Avoid typing secrets.</Text> : null}
      {!inputHint ? <View style={styles.inline}>
        <TextInput style={[styles.input, styles.flex]} accessibilityLabel="Text for the focused field"
          placeholder="Type on host" autoCapitalize="none" autoCorrect={false} value={text} editable={touch} onChangeText={setText} />
        <Action label="Type" small disabled={!touch || !text} onPress={() => void send({ type: 'type', text }, () => setText(''))} />
      </View> : null}
    </> : null}
  </ScrollView>;
}
