import { Mic } from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { AppState, NativeEventEmitter, NativeModules, PermissionsAndroid, Platform, Pressable, ScrollView, Text, View } from 'react-native';
import type { daemonClient } from './api.ts';
import { voiceStream } from './voiceStream.ts';
import { decode, wav } from './pcm.ts';
import { canDictate, voiceUrl, type AudioFeatures, type VoiceSession } from './voice.ts';
import { useTheme } from './theme.ts';
import { SettingSwitch } from './SettingsUI.tsx';
import { friendlyName } from './modelNames.ts';
import { Action, ErrorText, Group, IconButton, Row, Sheet, errorText, TextInput, useStyles } from './ui.tsx';

type Client = ReturnType<typeof daemonClient>;
export type VoiceHost = { client: Client; features: AudioFeatures; origin: string; manage: boolean; name: string; asr?: 'batch' | 'streaming' };
type Event = { owner: string; kind: 'open' | 'pcm' | 'message' | 'error'; data: string };
const audio = NativeModules.BrazierVoice;
let counter = 0;

async function permission() {
  if (!audio) throw Error('Install a build with microphone support.');
  const allowed = Platform.OS === 'android'
    ? await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.RECORD_AUDIO) === PermissionsAndroid.RESULTS.GRANTED
    : await audio.permission();
  if (!allowed) throw Error('Allow microphone access in device settings to use voice.');
}

type Controls = { stop: () => void; interrupt: () => void; mute: (value: boolean) => void };
type Turn = { label: string; text: string };
type Mode = 'dictate' | 'voice' | 'setup';

export function VoiceSheet({ host, mode, close, insert }: {
  host: VoiceHost; mode: Mode; close: () => void; insert: (text: string) => void;
}) {
  const styles = useStyles();
  const { client, features } = host;
  const dictating = mode === 'dictate';
  const controls = useRef<Controls | null>(null);
  const frames = useRef<Uint8Array[]>([]);
  const [phase, setPhase] = useState<'idle' | 'starting' | 'live' | 'transcribing'>('idle');
  const [error, setError] = useState('');
  const [muted, setMuted] = useState(false);
  const [tools, setTools] = useState(false);
  const [model, setModel] = useState('');
  const [models, setModels] = useState<string[]>([]);
  const [persona, setPersona] = useState('');
  const [turns, setTurns] = useState<Turn[]>([]);
  const [level, setLevel] = useState(0);
  const mounted = useRef(false);
  const scroll = useRef<ScrollView>(null);
  const realtime = features.audio_interfaces?.realtime_voice;
  const add = (label: string, text: string, replace = false) => setTurns(prev => [
    ...(replace && prev.at(-1)?.label === label ? prev.slice(0, -1) : prev.slice(-199)), { label, text },
  ]);

  function leave() {
    controls.current?.stop();
    mounted.current = false;
    close();
  }

  async function finishDictation() {
    if (!controls.current) return;
    controls.current.stop();
    setPhase('transcribing');
    try {
      const batch = features.audio_interfaces?.batch_asr?.available;
      const streaming = features.audio_interfaces?.streaming_asr?.available;
      const preferStreaming = streaming && (host.asr === 'streaming' || !batch);
      const data = wav(frames.current);
      let text = '';
      try {
        text = (await client.transcribe(data, preferStreaming ? 'streaming-asr' : undefined)).text;
      } catch (cause) {
        if (!batch || !streaming) throw cause;
      }
      if (mounted.current && batch && streaming && !text?.trim())
        text = (await client.transcribe(data, preferStreaming ? undefined : 'streaming-asr')).text;
      if (!text?.trim()) throw Error('No speech detected. Try again.');
      if (mounted.current) { insert(text.trim()); leave(); }
    } catch (cause) {
      if (mounted.current) { setError(errorText(cause)); setPhase('idle'); }
    } finally { frames.current = []; }
  }

  async function start(renew = false, initiallyMuted = false) {
    if (controls.current) return;
    setPhase('starting');
    setError('');
    if (!renew) setTurns([]);
    setMuted(initiallyMuted);
    frames.current = [];
    const owner = String(++counter);
    let session: VoiceSession | undefined;
    let listener: ReturnType<NativeEventEmitter['addListener']> | undefined;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    let stopped = false;
    let stream: ReturnType<typeof voiceStream> | undefined;
    function stop() {
      if (stopped) return;
      stopped = true;
      clearTimeout(timeout);
      listener?.remove();
      stream?.stop();
      audio?.stop(owner);
      controls.current = null;
      if (session) return client.stopVoice(session.id).catch(() => {
        if (mounted.current && !controls.current) setError('Could not confirm the host ended the call.');
      });
    }
    async function renewCall(silent: boolean) {
      if (stopped) return;
      setPhase('starting');
      const ended = await stop();
      if (!mounted.current) return;
      if (!ended || AppState.currentState !== 'active') { setPhase('idle'); return; }
      add('Voice', 'New session started. Earlier turns are shown here but are outside the new model context.');
      await start(true, silent);
    }
    function fail(message: string) {
      if (stopped) return;
      stop();
      setError(message);
      setPhase('idle');
    }
    controls.current = {
      stop, interrupt: () => stream?.interrupt(),
      mute(value) { stream?.mute(value); setMuted(value); },
    };
    try {
      await permission();
      if (stopped) return;
      // Keep the microphone off during a potentially long cold model start.
      if (!dictating) {
        session = await client.startVoice(model, persona);
        if (stopped) { await client.stopVoice(session.id); return; }
      }
      if (AppState.currentState === 'background') { fail('Return to the app to use voice.'); return; }
      const events = new NativeEventEmitter(audio);
      listener = events.addListener('BrazierVoice', (event: Event) => {
        if (stopped || event.owner !== owner) return;
        try {
          if (event.kind === 'error') fail(event.data);
          else if (event.kind === 'open' && session) {
            clearTimeout(timeout);
            stream = voiceStream({
              session, tools, muted: initiallyMuted, turn: add, level: setLevel, fail, renew: renewCall,
              execute: client.voiceTool, send: text => audio.send(owner, text),
              flush: () => audio.flush(owner), play: data => audio.play(owner, data),
            });
            setPhase('live');
          } else if (event.kind === 'message') stream?.message(event.data);
          else if (event.kind === 'pcm') {
            if (dictating) frames.current.push(decode(event.data));
            else stream?.capture(event.data);
          }
        } catch { fail('Unexpected voice data from the host.'); }
      });
      await audio.start(owner);
      if (stopped) { audio.stop(owner); return; }
      if (session) {
        timeout = setTimeout(() => fail('Voice connection timed out.'), 20000);
        audio.connect(owner, voiceUrl(host.origin, session), session.ws_protocol);
      } else {
        setPhase('live');
        timeout = setTimeout(() => void finishDictation(), 60000);
      }
    } catch (cause) { fail(errorText(cause)); }
  }

  useEffect(() => {
    mounted.current = true;
    const sub = AppState.addEventListener('change', state => { if (state === 'background') leave(); });
    if (mode !== 'setup') void start();
    if (!dictating) void client.library().then(items => {
      if (mounted.current) setModels(items.map(m => m.id).filter(id => /^(vllm-omni|fish-mlx):/.test(id)));
    }, () => undefined);
    return () => { mounted.current = false; sub.remove(); controls.current?.stop(); };
  }, []);

  return <Sheet visible title={dictating ? 'Dictate' : 'Voice'} onClose={leave}>
    <ScrollView ref={scroll} contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled"
      onContentSizeChange={() => { if (phase === 'live') scroll.current?.scrollToEnd(); }}>
      <Text style={styles.label}>{host.name} · {dictating ? 'Up to 60 seconds' : realtime?.engine || 'Realtime voice'}</Text>
      {error ? <ErrorText message={error} /> : null}
      {phase === 'idle' && !dictating ? <>
        <Text style={styles.listMeta}>Starts a separate conversation. Chat history stays in Chat. Audio goes to this host.</Text>
        {!realtime?.available ? <Text style={styles.body}>Set up a compatible voice model and engine on the host first.</Text> : null}
        <Group title="Voice model">{['', ...models].map(id => <Row key={id} checked={model === id} title={id ? friendlyName(id) : 'Host default'} onPress={() => setModel(id)} />)}</Group>
        <TextInput multiline style={styles.input} accessibilityLabel="Voice persona" placeholder="Use the default persona"
          value={persona} onChangeText={setPersona} />
        {realtime?.native_tools ? <Group><Row title="Allow host tools" detail="They run without asking first"
          trailing={<SettingSwitch accessibilityLabel="Allow host tools" value={tools} onValueChange={setTools} />} /></Group> : null}
      </> : null}
      {turns.map((turn, i) => <View key={i} style={styles.field}>
        <Text style={styles.label}>{turn.label}</Text><Text selectable style={styles.body}>{turn.text}</Text>
      </View>)}
    </ScrollView>
    <View style={styles.settingsFooter}>
      {phase === 'idle' ? <Action label={dictating ? 'Record' : 'Start voice'} disabled={!dictating && !realtime?.available} onPress={() => void start()} />
        : <Text accessibilityLiveRegion="polite" style={[styles.body, { textAlign: 'center', fontWeight: '600' }]}>{phase === 'starting' ? 'Connecting…' :
          phase === 'transcribing' ? 'Transcribing…' : dictating ? 'Recording…' : muted ? 'Muted' : 'Listening'}</Text>}
      {phase === 'live' && !dictating ? <>
        <View style={styles.track}><View style={[styles.trackFill, { width: `${level * 100}%` }]} /></View>
        <View style={[styles.row, { justifyContent: 'center' }]}>
          <Action small quiet label={muted ? 'Unmute' : 'Mute'} onPress={() => controls.current?.mute(!muted)} />
          <Action small quiet label="Interrupt" onPress={() => controls.current?.interrupt()} />
        </View>
      </> : null}
      {dictating && phase === 'live' ? <Action label="Insert transcript" onPress={() => void finishDictation()} /> : null}
      <Action quiet danger={!dictating && phase === 'live'} label={!dictating && phase === 'live' ? 'End call' : 'Cancel'} onPress={leave} />
    </View>
  </Sheet>;
}

export function VoiceButton({ host, mode, insert, disabled }: {
  host: VoiceHost; mode: Mode; insert: (text: string) => void; disabled?: boolean;
}) {
  const styles = useStyles();
  const [open, setOpen] = useState(false);
  if (mode === 'dictate' && !canDictate(host.features)) return null;
  return <>
    {mode === 'setup' ? <Action label="Voice" quiet onPress={() => setOpen(true)} /> :
      mode === 'voice' ? <Pressable accessibilityRole="button" accessibilityLabel="Start full-duplex voice chat"
        disabled={disabled} style={styles.send} onPress={() => setOpen(true)}><Waveform primary /></Pressable>
        : <IconButton icon={Mic} label="Dictate" disabled={disabled} onPress={() => setOpen(true)} />}
    {open ? <VoiceSheet host={host} mode={mode} close={() => setOpen(false)} insert={insert} /> : null}
  </>;
}

export function Waveform({ primary = false }: { primary?: boolean }) {
  const palette = useTheme();
  return <View style={{ flexDirection: 'row', gap: 2, alignItems: 'center' }}>
    {[8, 16, 22, 12, 6].map(height => <View key={height} style={{
      height, width: 3, borderRadius: 2, backgroundColor: primary ? palette.onAccent : palette.accent,
    }} />)}
  </View>;
}
