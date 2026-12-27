import { ChevronDown, ChevronRight, ImagePlus, Menu, Sparkles, X } from 'lucide-react-native';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AppState, Image, Keyboard, Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { DaemonError, waitingForTurn, type Model } from './api.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { Gallery } from './Gallery.tsx';
import { whenLabel } from './history.ts';
import { imageSizes, videoSizes } from './local/images.ts';
import {
  entryDetails, frameSlots, generateBody, generationModels, generationProgress, historyEntry, isCancellation,
  modelLabel, photoProblem, sizePresets, type ActiveGeneration, type FrameSlot, type GenerateForm, type Generator, type HistoryEntry, type Modality,
} from './media.ts';
import { MediaView } from './Media.tsx';
import { pickPhoto } from './photos.ts';
import { useTheme } from './theme.ts';
import { WorkspaceDrawer, type Navigation } from './WorkspaceDrawer.tsx';
import { Glyph, Action, dragDismiss, ErrorText, errorText, Group, Header, IconButton, KeyboardScreen, Row, Segmented, Sheet, TextInput, useStyles } from './ui.tsx';

const blank = (modality: Modality): GenerateForm => ({
  modality, modelId: '', prompt: '', negative: '', steps: '', seed: '', frames: '',
  width: sizePresets[modality][0]![0], height: sizePresets[modality][0]![1],
});

/**
 * Image and video generation on a paired host, the mobile form of the desktop's Generate mode, and image
 * generation on this device.
 */
// Polls, a second apart, of a host that has gone idle before a request still open is given up for the host's history.
const ORPHAN_POLLS = 15;

export function Generate({ generator: api, hostName, visible, navigation, onUnauthorized, onOpenModels, onBackgroundComplete }: {
  generator: Generator; hostName: string; visible: boolean; navigation: Navigation; onUnauthorized: (error: unknown) => void;
  /** On this device: where image models are added. */
  onOpenModels?: () => void;
  /** Fires when a generation finishes in foreground while another tab is visible. */
  onBackgroundComplete?: (notice: { title: string; body: string }) => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [models, setModels] = useState<Model[] | null>(null);
  /** The model list could not be read, which is not the same as the host having none. */
  const [unlisted, setUnlisted] = useState(false);
  const [form, setForm] = useState(() => blank('image'));
  const [history, setHistory] = useState<HistoryEntry[]>([]);
  const [shown, setShown] = useState<HistoryEntry | null>(null);
  const [active, setActive] = useState<ActiveGeneration | null>(null);
  const [running, setRunning] = useState(false);
  // This user's job is waiting behind another user's on the host.
  const [queued, setQueued] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState('');
  const [showModels, setShowModels] = useState(false);
  const [showDrawer, setShowDrawer] = useState(false);
  const [more, setMore] = useState(false);
  // Photos for a video model that starts from one: shown from the phone's copy, sent as the host's id for it.
  const [photos, setPhotos] = useState<Partial<Record<FrameSlot, { uri: string; sha256: string }>>>({});
  const [uploading, setUploading] = useState<FrameSlot | null>(null);
  const alive = useRef(true);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const notifyBackgroundDone = (entry: HistoryEntry) => {
    if (!visibleRef.current && AppState.currentState === 'active') {
      const labelText = entry.modality === 'video' ? 'Video ready' : 'Image ready';
      const detail = entry.prompt.replace(/\s+/g, ' ').trim().slice(0, 100);
      onBackgroundComplete?.({ title: labelText, body: detail || 'Your image or video is ready.' });
    }
  };
  // When a host job this screen is still owed the result of was started.
  const awaited = useRef<{ started: number; known: Set<string>; checked?: boolean } | null>(null);
  const [resumed, setResumed] = useState(0);
  // The request this screen is waiting on; replaced or cleared once its answer no longer matters.
  const waiting = useRef<{ started: number; known: Set<string>; checked?: boolean } | null>(null);
  // Set once the app has been suspended under that request: it may never answer, so the host is asked instead.
  const orphan = useRef<object | null>(null);
  // How many times in a row the host has said it is not working while that request is still open.
  const idle = useRef({ job: null as object | null, polls: 0, seen: false });
  const settle = (found: ActiveGeneration | null) => {
    const job = waiting.current;
    if (!job || !api.watch || !alive.current) return;
    if (idle.current.job !== job) idle.current = { job, polls: 0, seen: false };
    // A job waiting behind another user's is not running yet, and is not lost either.
    if (found || api.queued?.()) { idle.current.seen = true; idle.current.polls = 0; return; }
    // A connection lost while the app is open (a change of network) can stay silent too: a host that worked on
    // the job and has since been idle this long has answered, and the answer did not arrive.
    if (idle.current.seen && (idle.current.polls += 1) >= ORPHAN_POLLS) orphan.current = job;
    if (orphan.current !== job) return;
    waiting.current = null;
    awaited.current = job;
    setRunning(false); setCancelling(false);
    setResumed((count) => count + 1);
  };
  const scroll = useRef<ScrollView>(null);
  // Android does not move the history search above the keyboard by itself: leave room under the list and bring
  // the field to the top while it is being typed in.
  const galleryTop = useRef(0);
  const searching = useRef(false);
  const [keyboard, setKeyboard] = useState(0);
  const showSearch = () => { if (searching.current) scroll.current?.scrollTo({ y: galleryTop.current, animated: true }); };
  useEffect(() => {
    if (Platform.OS !== 'android') return;
    const shown = Keyboard.addListener('keyboardDidShow', (event) => setKeyboard(event.endCoordinates.height));
    const hidden = Keyboard.addListener('keyboardDidHide', () => setKeyboard(0));
    return () => { shown.remove(); hidden.remove(); };
  }, []);
  useEffect(() => { if (keyboard) requestAnimationFrame(showSearch); }, [keyboard]);
  const set = (change: Partial<GenerateForm>) => setForm((previous) => ({ ...previous, ...change }));

  function report(cause: unknown) {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    else setError(errorText(cause));
  }

  async function loadModels() {
    try {
      const found = await api.models();
      if (!alive.current) return;
      setModels(found);
      setUnlisted(false);
      // A model on this device can have been deleted in Models since it was chosen.
      setForm((previous) => previous.modelId && !(api.local && !found.some(({ id }) => id === previous.modelId)) ? previous
        : { ...previous, modelId: generationModels(found, previous.modality)[0]?.id ?? '' });
    } catch (cause) {
      if (alive.current) { setModels((previous) => previous ?? []); setUnlisted(true); report(cause); }
    }
  }

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, [api]);

  // Read again whenever the screen is shown, and when a job that was not started here ends: a host also lists
  // what its desktop app and other phones made.
  useEffect(() => {
    if (!visible || active) return;
    api.history().then((saved) => {
      if (!alive.current) return;
      setHistory(saved);
      // A job whose answer never arrived (the app was suspended or closed) is shown from the host's history.
      const since = awaited.current;
      const made = since === null ? undefined : saved.find(({ id, createdAt }) =>
        !since.known.has(id) && Date.parse(createdAt) >= since.started);
      if (made) { awaited.current = null; setError(''); setShown(made); notifyBackgroundDone(made); return; }
      if (since === null) return;
      // Nothing new, and the host is no longer working: the job failed or was stopped there.
      void api.active().then((found) => {
        if (found || !alive.current || awaited.current !== since) return;
        // Still waiting its turn behind another user's job: look again shortly.
        if (api.queued?.()) {
          setTimeout(() => { if (alive.current && awaited.current === since) setResumed((count) => count + 1); }, 5_000);
          return;
        }
        // The host lists a result a moment after it stops working: look once more before calling it lost.
        if (!since.checked) {
          since.checked = true;
          setTimeout(() => { if (alive.current && awaited.current === since) setResumed((count) => count + 1); }, 5_000);
          return;
        }
        awaited.current = null;
        setError('The connection was lost and the host did not finish this generation. Try again.');
      }, () => undefined);
    }, () => undefined);
  }, [api, visible, !!active, resumed]);

  // The system closes the connection of an app it suspends; the host finishes the job and keeps the result.
  const busyNow = useRef(false);
  useEffect(() => {
    const listener = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        cancelCompletionNotice('generate:active');
        // A request open when the app was suspended can stay silent for good. If the host is no longer
        // working, stop waiting for it and read the result from the host's history.
        if (waiting.current && api.watch) {
          orphan.current = waiting.current;
          void api.active().then(settle, () => undefined);
        }
        setResumed((count) => count + 1);
      } else if (state === 'background' && busyNow.current && api.watch) {
        noticeWhenDone(
          'generate:active',
          api.watch,
          'Generation finished',
          'Your image or video is ready.',
          { screen: 'generate', targetId: 'active', account: navigation.account },
        );
      }
    });
    return () => listener.remove();
  }, [api, navigation.account]);

  // The screen stays mounted behind the chat, so models installed on the host
  // since it was last open are picked up when it is shown again.
  useEffect(() => {
    if (visible) void loadModels();
  }, [api, visible]);

  // The host runs one generation at a time, so this also shows one started
  // from a chat or another device, and lets it be cancelled here. This device
  // only runs what this screen started.
  useEffect(() => {
    if (api.local && !running) return undefined;
    let current = true;
    const poll = () => api.active().then((found) => {
      if (current) { setActive(found); setQueued(api.queued?.() === true); settle(found); }
    }, () => undefined);
    void poll();
    const timer = setInterval(poll, running || active ? 1000 : 5000);
    return () => { current = false; clearInterval(timer); };
  }, [api, running, !!active]);

  const choices = generationModels(models ?? [], form.modality);
  const sizes = !api.local ? sizePresets[form.modality] : form.modality === 'video' ? videoSizes : imageSizes;
  // This device makes videos only once a video model is on it.
  const modalities = !api.local || generationModels(models ?? [], 'video').length > 0 || form.modality === 'video';
  const busy = running || !!active;
  const slots = api.upload && form.modality === 'video' ? frameSlots(models?.find(({ id }) => id === form.modelId)) : [];
  const frames = Object.fromEntries(slots.flatMap(({ slot }) => photos[slot] ? [[slot, photos[slot].sha256]] : []));

  async function attach(slot: FrameSlot) {
    if (!api.upload || uploading) return;
    setError('');
    try {
      const photo = await pickPhoto();
      if (!photo || !alive.current) return;
      const problem = photoProblem(photo);
      if (problem) { setError(problem); return; }
      setUploading(slot);
      const sha256 = await api.upload(photo);
      if (alive.current) setPhotos((previous) => ({ ...previous, [slot]: { uri: photo.uri, sha256 } }));
    } catch (cause) {
      if (alive.current) report(cause);
    } finally {
      if (alive.current) setUploading(null);
    }
  }
  busyNow.current = busy;
  const progress = generationProgress(active);

  function switchModality(modality: Modality) {
    if (modality === form.modality) return;
    const [width, height] = (!api.local ? sizePresets[modality] : modality === 'video' ? videoSizes : imageSizes)[0]!;
    set({ modality, width, height, modelId: generationModels(models ?? [], modality)[0]?.id ?? '' });
  }

  async function generate() {
    if (busy) return;
    const body = generateBody(form, frames);
    if (typeof body === 'string') { setError(body); return; }
    setError('');
    Keyboard.dismiss();
    setRunning(true);
    // A minute's allowance for a host whose clock differs from this device's.
    const job = { started: Date.now() - 60_000, known: new Set(history.map(({ id }) => id)) };
    waiting.current = job;
    awaited.current = null;
    if (api.watch) allowCompletionNotice();
    try {
      const result = await api.generate(form.modality, body);
      if (waiting.current !== job) return;
      const entry = historyEntry(`${Date.now()}-${result.blob.sha256.slice(0, 8)}`, form.modality, body, result,
        new Date().toISOString());
      // The history is a convenience; a result that could not be listed is still shown.
      const saved = await api.addHistory(entry).catch(() => null);
      if (!alive.current) return;
      if (saved) setHistory(saved);
      setShown(entry);
      notifyBackgroundDone(entry);
    } catch (cause) {
      if (!alive.current || waiting.current !== job) return;
      if (isCancellation(cause)) setError('Generation stopped.');
      else if (api.watch && !(cause instanceof DaemonError && cause.status !== undefined)) {
        // The connection broke, not the job: follow it on the host and show what it makes.
        awaited.current = job;
        setResumed((count) => count + 1);
      } else report(cause);
    } finally {
      if (alive.current && waiting.current === job) {
        waiting.current = null;
        setRunning(false); setCancelling(false); setActive(null);
      }
    }
  }

  async function cancel() {
    setCancelling(true);
    // False when the host has not registered the job yet: Cancel must stay usable.
    let stopping = false;
    try {
      stopping = await api.cancel();
    } catch (cause) {
      report(cause);
    } finally {
      if (!running || !stopping) setCancelling(false);
    }
  }

  async function remove(entry: HistoryEntry) {
    try {
      const saved = await api.removeHistory(entry);
      if (!alive.current) return;
      setHistory(saved);
      setShown((current) => current?.id === entry.id ? null : current);
    } catch (cause) {
      if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
      throw cause;
    }
  }

  function reuse(entry: HistoryEntry) {
    // An entry a host recorded without a size keeps the size already chosen, unless the kind changes.
    const [width, height] = entry.width > 0 && entry.height > 0 ? [entry.width, entry.height]
      : entry.modality === form.modality ? [form.width, form.height] : sizePresets[entry.modality][0]!;
    setError('');
    setShown(null);
    scroll.current?.scrollTo({ y: 0, animated: true });
    setMore(!!entry.negativePrompt || entry.steps != null || entry.seed != null || entry.frames != null);
    setForm({
      modality: entry.modality, prompt: entry.prompt, negative: entry.negativePrompt, width, height,
      modelId: generationModels(models ?? [], entry.modality).some(({ id }) => id === entry.modelId)
        ? entry.modelId : generationModels(models ?? [], entry.modality)[0]?.id ?? '',
      steps: entry.steps != null ? String(entry.steps) : '', seed: entry.seed != null ? String(entry.seed) : '',
      frames: entry.frames != null ? String(entry.frames) : '',
    });
  }

  // A host's models are named by their ids; this device's ids are directory names.
  const label = useCallback(
    (id: string) => (api.local ? models?.find((model) => model.id === id)?.name : undefined) ?? modelLabel(id),
    [api, models]);

  const field = (label: string, value: string, onChange: (text: string) => void, placeholder: string) =>
    <View style={[styles.flex, { gap: 4 }]}>
      <Text style={styles.label}>{label}</Text>
      <TextInput accessibilityLabel={label} style={styles.input} value={value} onChangeText={onChange}
        placeholder={placeholder} keyboardType="number-pad" editable={!running} />
    </View>;

  const openDrawer = () => { Keyboard.dismiss(); setShowDrawer(true); };
  const extras = [form.negative.trim(), form.steps, form.seed, form.modality === 'video' ? form.frames : ''].filter(Boolean).length;

  return <KeyboardScreen onEdgeSwipe={openDrawer}>
    <Header left={<IconButton filled icon={Menu} label="Menu" onPress={openDrawer} />} title="Generate"
      subtitle={form.modelId ? label(form.modelId) : 'Choose model'} titleLabel="Choose generation model" titleDisabled={running}
      onTitle={() => setShowModels(true)} />
    <ScrollView ref={scroll} style={styles.flex} contentContainerStyle={[styles.panel, keyboard ? { paddingBottom: keyboard } : null]} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {!modalities ? null : <Segmented label="Kind" disabled={running} value={form.modality} onChange={switchModality} options={[['image', 'Image'], ['video', 'Video']]} />}
      {models && !choices.length && !unlisted ? <View style={[styles.card, { gap: 12 }]}>
        <Text style={styles.body}>
          {api.local ? `No ${form.modality} model is on this device. Add one in Models${form.modality === 'image' ? ' from a Hugging Face repository' : ''}.`
            : `No ${form.modality} model is installed on ${hostName}. Add one in Settings → Models, or in the desktop app.`}
        </Text>
        {onOpenModels ? <Action label="Add a model" onPress={onOpenModels} /> : null}
      </View> : null}
      <TextInput accessibilityLabel="Prompt" style={[styles.input, styles.invite, { minHeight: 112, borderRadius: 18, padding: 15, paddingTop: 14, fontSize: 17, backgroundColor: palette.card }]} multiline value={form.prompt}
        onChangeText={(prompt) => set({ prompt })} editable={!running}
        placeholder={form.modality === 'image' ? 'Describe the image' : 'Describe the video'} />
      <ScrollView horizontal showsHorizontalScrollIndicator={false} keyboardShouldPersistTaps="handled" style={{ marginHorizontal: -16 }}
        contentContainerStyle={{ gap: 8, paddingHorizontal: 16 }} accessibilityRole="radiogroup" accessibilityLabel="Size">
        {sizes.map(([width, height]) => {
          const on = form.width === width && form.height === height;
          const scale = 15 / Math.max(width, height);
          return <Pressable key={`${width}x${height}`} accessibilityRole="radio" accessibilityState={{ checked: on, disabled: running }}
            accessibilityLabel={`${width} by ${height}`} disabled={running} style={[styles.chip, on && styles.chipOn, running && styles.disabled]} onPress={() => set({ width, height })}>
            <View style={{ width: width * scale, height: height * scale, borderRadius: 2.5, borderWidth: 1.5, borderColor: on ? palette.accent : palette.muted }} />
            <Text style={[styles.chipText, on && { color: palette.accent }]}>{width}×{height}</Text>
          </Pressable>;
        })}
      </ScrollView>
      <Pressable accessibilityRole="button" accessibilityState={{ expanded: more }} hitSlop={6} onPress={() => setMore(!more)} style={[styles.inline, { paddingHorizontal: 4 }]}>
        <Text style={[styles.label, { fontSize: 14 }]}>More options{!more && extras ? `  ·  ${extras} set` : ''}</Text>
        <Glyph icon={more ? ChevronDown : ChevronRight} size={16} color={palette.muted} />
      </Pressable>
      {more ? <View style={[styles.card, { gap: 12 }]}>
        <View style={styles.field}>
          <Text style={styles.label}>Leave out</Text>
          <TextInput accessibilityLabel="Negative prompt" style={styles.input} value={form.negative}
            onChangeText={(negative) => set({ negative })} editable={!running} placeholder="Negative prompt" />
        </View>
        <View style={{ flexDirection: 'row', gap: 10 }}>
          {field('Steps', form.steps, (steps) => set({ steps }), 'Default')}
          {field('Seed', form.seed, (seed) => set({ seed }), 'Random')}
          {form.modality === 'video' ? field('Frames', form.frames, (frames) => set({ frames }), 'Default') : null}
        </View>
      </View> : null}
      {slots.map(({ slot, label }) => {
        const photo = photos[slot];
        return <View key={slot} style={styles.row}>
          {photo ? <Image accessibilityLabel={label} source={{ uri: photo.uri }}
            style={{ width: 56, height: 56, borderRadius: 8, backgroundColor: palette.raised }} /> : null}
          <View style={styles.flex}>
            <Action icon={ImagePlus} label={uploading === slot ? `Sending to ${hostName}…` : photo ? `Change ${label.toLowerCase()}` : label}
              quiet disabled={running || !!uploading} onPress={() => void attach(slot)} />
          </View>
          {photo ? <IconButton icon={X} label={`Remove ${label.toLowerCase()}`} disabled={running}
            onPress={() => setPhotos(({ [slot]: _, ...rest }) => rest)} /> : null}
        </View>;
      })}
      {error ? <ErrorText message={error} /> : null}
      {busy ? <View style={styles.card}>
        <Text accessibilityRole="progressbar" style={styles.listText}>
          {cancelling ? 'Stopping…' : running && !active && queued ? waitingForTurn(hostName) : progress.label}
        </Text>
        {active && !running ? <Text numberOfLines={2} style={styles.listMeta}>
          {active.origin === 'model' ? 'Started by a chat' : 'Started elsewhere'}: {active.prompt}
        </Text> : null}
        <View style={styles.track}><View style={[styles.trackFill, { width: `${Math.round((progress.fraction ?? 0) * 100)}%` }]} /></View>
        <Action label="Cancel" quiet disabled={cancelling} onPress={() => void cancel()} />
      </View> : <Action icon={Sparkles} label={form.modality === 'image' ? 'Generate image' : 'Generate video'}
        disabled={!form.modelId || !form.prompt.trim() || !!uploading} onPress={() => void generate()} />}
      {shown ? <View style={{ gap: 8 }}>
        <MediaView credential={api} blob={shown.blob} />
        <Text selectable style={styles.body}>{shown.prompt}</Text>
        <Text style={styles.listMeta}>
          {[label(shown.modelId), entryDetails(shown), whenLabel(shown.createdAt)].filter(Boolean).join(' · ')}
        </Text>
      </View> : null}
      <Text accessibilityRole="header" style={[styles.heading, { marginTop: 12 }]} onLayout={(event) => { galleryTop.current = event.nativeEvent.layout.y; }}>History</Text>
      <Gallery source={api} history={history} label={label} reuseDisabled={running} onReuse={reuse} onRemove={remove}
        onSearchFocus={(focused) => { searching.current = focused; showSearch(); }}
        emptyText={api.local ? 'Images and videos you generate here are kept on this phone.'
          : `Images and videos generated on ${hostName} are listed here, whichever device started them.`} />
    </ScrollView>
    <Sheet title={form.modality === 'image' ? 'Image model' : 'Video model'} visible={showModels}
      onClose={() => setShowModels(false)}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        <Group>{choices.map(({ id, engine }) => <Row key={id} title={label(id)} detail={engine} checked={id === form.modelId}
          onPress={() => { set({ modelId: id }); setShowModels(false); }} />)}</Group>
        {!choices.length ? <Text style={[styles.emptyText, { paddingVertical: 12 }]}>
          {unlisted ? `Could not read the models on ${hostName}.` : models ? `No ${form.modality} model is installed on ${hostName}.` : 'Loading models…'}
        </Text> : null}
      </ScrollView>
    </Sheet>
    <WorkspaceDrawer open={showDrawer} onClose={() => setShowDrawer(false)} navigation={navigation} current="generate" busy={running} />
  </KeyboardScreen>;
}
