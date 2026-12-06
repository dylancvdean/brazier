import { useEffect, useMemo, useRef, useState } from 'react';
import { Alert, BackHandler, Platform, Pressable, ScrollView, Switch, Text, TextInput, View } from 'react-native';
import { type daemonClient, DaemonError, UnreachableError } from './api.ts';
import { engineLabel, modelEngine, modelName, type ChatTemplate, type DraftOptions, type HostModel } from './hostModels.ts';
import {
  defaultLabel, emptyProfile, fieldGroups, groupCount, KIND_BLURB, listText, modelKindFor, numberText, parseList, parseNumber,
  profileIsEmpty, sameProfile, withField, type Adapter, type ControlNetBinding, type Field, type FieldGroup,
  type HostDefaults, type HostField, type LoraBinding, type ModelKind, type ModelProfile, type NumberField,
} from './modelSettings.ts';
import { withReconnect } from './reconnect.ts';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, dragDismiss, ErrorText, errorText, IconButton, KeyboardScreen, Sheet, useStyles } from './ui.tsx';

type Client = ReturnType<typeof daemonClient>;
type Choice = { value: string; label: string };
type Picker = { title: string; current: string; choices: Choice[]; onPick: (value: string) => void };

/**
 * One model's saved settings on the paired host. These are the host's own defaults for the model, the ones the
 * desktop app edits: they apply whenever it is used, from any device.
 */
export function ModelSettings({ client, model, kind, profile, defaults, models, hostName, onSaved, onClose }: {
  client: Client; model: HostModel; kind: ModelKind; profile: ModelProfile | undefined; defaults: HostDefaults | null;
  models: readonly HostModel[]; hostName: string;
  onSaved: (models: Record<string, ModelProfile>) => void; onClose: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [saved, setSaved] = useState<ModelProfile>(profile ?? emptyProfile(kind));
  const [draft, setDraft] = useState<ModelProfile>(saved);
  // What is typed in a number or list field, kept as typed so "0." or a trailing comma is not rewritten mid-entry.
  const [typed, setTyped] = useState<Record<string, string>>({});
  // Number fields holding something that cannot be saved.
  const [bad, setBad] = useState<Record<string, boolean>>({});
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const [picker, setPicker] = useState<Picker | null>(null);
  const [adapters, setAdapters] = useState<Adapter[] | null>(null);
  const [drafts, setDrafts] = useState<DraftOptions | null>(null);
  const [template, setTemplate] = useState<ChatTemplate | 'loading' | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);

  const engine = modelEngine(model);
  const groups = useMemo(
    () => fieldGroups({ modelId: model.id, kind, engine, defaults: defaults ?? { settings: null, hardware: null } }),
    [model.id, kind, engine, defaults]);
  const fields = useMemo(() => groups.flatMap((group) => group.fields), [groups]);
  const invalid = Object.values(bad).some(Boolean);
  const dirty = !sameProfile(draft, saved);

  const wants = (type: Field['type']) => fields.some((field) => field.type === type);
  const needsAdapters = wants('loras') || wants('control_nets');
  const needsDrafts = wants('draft');
  useEffect(() => {
    let current = true;
    if (needsAdapters) void client.adapters().then((found) => { if (current) setAdapters(found); }, () => { if (current) setAdapters([]); });
    if (needsDrafts) void client.draftOptions(model.id).then((found) => { if (current) setDrafts(found); }, () => undefined);
    return () => { current = false; };
  }, [client, model.id, needsAdapters, needsDrafts]);

  const templateOpen = groups.some((group) => isOpen(group) && group.fields.some((field) => field.type === 'template'));
  useEffect(() => {
    if (!templateOpen || template) return;
    let current = true;
    setTemplate('loading');
    void client.chatTemplate(model.id).then((found) => { if (current) setTemplate(found); },
      () => { if (current) setTemplate({ chat_template: null, source: 'missing' }); });
    return () => { current = false; };
  // The template is fetched once, when its group is first opened.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [templateOpen]);

  function isOpen(group: FieldGroup): boolean {
    return open[group.title] ?? !!group.open;
  }
  const set = (key: string, value: unknown) => setDraft((current) => withField(current, key, value));

  function leave() {
    if (!dirty) return onClose();
    Alert.alert('Discard changes?', `The changes to ${name} have not been saved to ${hostName}.`, [
      { text: 'Keep editing', style: 'cancel' },
      { text: 'Discard', style: 'destructive', onPress: onClose },
    ]);
  }
  // Android's back leaves the editor the way the on-screen button does, asking first when there are changes.
  const leaveRef = useRef(leave);
  leaveRef.current = leave;
  useEffect(() => {
    const listener = BackHandler.addEventListener('hardwareBackPress', () => { leaveRef.current(); return true; });
    return () => listener.remove();
  }, []);

  async function send(action: () => Promise<Record<string, ModelProfile>>, next: (models: Record<string, ModelProfile>) => ModelProfile) {
    setSaving(true);
    setError('');
    try {
      // A phone that has just changed networks fails its first request; the draft stays on screen either way.
      const stored = await withReconnect({
        attempt: action, transient: (cause) => cause instanceof UnreachableError, wanted: () => mounted.current,
      });
      onSaved(stored);
      if (!mounted.current) return;
      const now = next(stored);
      setSaved(now);
      setDraft(now);
      setTyped({});
      setBad({});
    } catch (cause) {
      if (!mounted.current) return;
      setError(cause instanceof UnreachableError ? `Could not reach ${hostName}, so nothing was saved. Your changes are still here: try again when it is back.`
        : cause instanceof DaemonError && cause.status === 403
          ? `${hostName} refused: this phone is no longer paired with host management. Pair again with it turned on.`
          : errorText(cause));
    } finally {
      if (mounted.current) setSaving(false);
    }
  }
  const save = () => send(() => client.saveModelProfile(model.id, draft), (stored) => stored[model.id] ?? emptyProfile(kind));
  const reset = () => Alert.alert('Reset to defaults?',
    `${name} forgets every override here and follows ${hostName}\u2019s global defaults again.`, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Reset', style: 'destructive', onPress: () => void send(() => client.resetModelProfile(model.id), () => emptyProfile(kind)) },
    ]);

  const { name } = modelName(model);
  const input = { placeholderTextColor: palette.muted, keyboardAppearance: palette.dark ? 'dark' as const : 'light' as const,
    autoCapitalize: 'none' as const, autoCorrect: false };
  const label = (field: Field) => <Text style={styles.label}>{field.label}</Text>;
  const hint = (field: Field) => field.hint ? <Text style={styles.listMeta}>{field.hint}</Text> : null;
  const choiceRow = (field: Field, shown: string, choices: Choice[], current: string, onPick: (value: string) => void) =>
    <View key={field.key} style={styles.field}>
      {label(field)}
      <Pressable accessibilityRole="button" accessibilityLabel={`${field.label}: ${shown}`} style={[styles.input, styles.row, { justifyContent: 'space-between' }]}
        onPress={() => setPicker({ title: field.label, current, choices, onPick })}>
        <Text numberOfLines={1} style={[styles.body, styles.flex, current === '' && { color: palette.muted }]}>{shown}</Text>
        <Text style={styles.listMeta}>▾</Text>
      </Pressable>
      {hint(field)}
    </View>;

  function numberInput(field: NumberField, value: unknown, key: string, onChange: (value: number | null) => void) {
    const text = typed[key] ?? (typeof value === 'number' ? numberText(value) : '');
    const parsed = parseNumber(field, text);
    return <>
      <TextInput {...input} accessibilityLabel={field.label} style={styles.input} value={text} placeholder={defaultLabel(field)}
        keyboardType={Platform.OS === 'ios' ? 'numbers-and-punctuation' : 'numeric'} returnKeyType="done"
        onChangeText={(next) => {
          setTyped((current) => ({ ...current, [key]: next }));
          const result = parseNumber(field, next);
          setBad((current) => ({ ...current, [key]: 'error' in result }));
          if ('value' in result) onChange(result.value);
        }} />
      {'error' in parsed ? <Text accessibilityRole="alert" style={[styles.listMeta, { color: palette.danger }]}>{parsed.error}</Text> : null}
    </>;
  }

  function renderField(field: Field) {
    const value = draft[field.key];
    switch (field.type) {
      case 'number':
        return <View key={field.key} style={styles.field}>{label(field)}{numberInput(field, value, field.key, (next) => set(field.key, next))}{hint(field)}</View>;
      case 'text':
        return <View key={field.key} style={styles.field}>
          {label(field)}
          <TextInput {...input} accessibilityLabel={field.label} multiline={field.multiline} placeholder={field.placeholder ?? 'Default'}
            style={[styles.input, field.multiline && styles.invite]} value={typeof value === 'string' ? value : ''}
            onChangeText={(next) => set(field.key, next === '' ? null : next)} />
          {hint(field)}
        </View>;
      case 'list':
        return <View key={field.key} style={styles.field}>
          {label(field)}
          <TextInput {...input} accessibilityLabel={field.label} placeholder={field.placeholder} style={styles.input}
            value={typed[field.key] ?? listText(field, value)}
            onChangeText={(next) => { setTyped((current) => ({ ...current, [field.key]: next })); set(field.key, parseList(field, next)); }} />
          {hint(field)}
          {field.note ? <Text style={styles.listMeta}>{field.note}</Text> : null}
        </View>;
      case 'toggle': {
        const current = value == null ? '' : value ? 'on' : 'off';
        const options: Choice[] = [{ value: '', label: defaultLabel(field) }, { value: 'on', label: 'On' }, { value: 'off', label: 'Off' }];
        return <View key={field.key} style={styles.field}>
          {label(field)}
          <View accessibilityRole="radiogroup" accessibilityLabel={field.label} style={styles.segment}>
            {options.map((option) => <Pressable key={option.value} accessibilityRole="radio" accessibilityState={{ checked: current === option.value }}
              style={[styles.segmentItem, current === option.value && styles.segmentOn]}
              onPress={() => set(field.key, option.value === '' ? null : option.value === 'on')}>
              <Text numberOfLines={1} style={[styles.segmentText, current === option.value && styles.segmentTextOn]}>{option.label}</Text>
            </Pressable>)}
          </View>
          {hint(field)}
        </View>;
      }
      case 'select': {
        const current = value == null ? '' : String(value);
        return choiceRow(field, current || defaultLabel(field),
          [{ value: '', label: defaultLabel(field) }, ...field.options.map((option) => ({ value: option, label: option }))], current,
          (next) => set(field.key, next === '' ? null : field.numeric ? Number(next) : next));
      }
      case 'subagent': {
        const current = typeof value === 'string' ? value : '';
        const others = models.filter((other) => other.id !== model.id && modelKindFor(other.id) === 'text')
          .map((other) => ({ value: other.id, label: modelName(other).name })).sort((a, b) => a.label.localeCompare(b.label));
        // A model that has since been removed stays listed, so the saved choice is never changed silently.
        const choices = [{ value: '', label: 'This model' }, ...others,
          ...(current && !others.some((other) => other.value === current) ? [{ value: current, label: modelName({ id: current }).name }] : [])];
        return choiceRow(field, choices.find((choice) => choice.value === current)?.label ?? 'This model', choices, current,
          (next) => set(field.key, next || null));
      }
      case 'draft': {
        const current = typeof value === 'string' ? value.trim() : '';
        const auto = drafts?.auto ? `Auto · ${drafts.auto.label}` : 'Auto · no draft installed';
        const offered = (drafts?.options ?? []).map((option) => ({
          value: option.value,
          label: `${option.label}${option.kind === 'family' ? ' · same family' : ''}${option.loadable ? '' : ' · needs a fork'}`,
        }));
        const choices = [{ value: '', label: auto }, { value: 'none', label: 'None' },
          ...(current && current !== 'none' && !offered.some((option) => option.value === current) ? [{ value: current, label: current }] : []),
          ...offered];
        return choiceRow(field, choices.find((choice) => choice.value === current)?.label ?? auto, choices, current,
          (next) => set(field.key, next || null));
      }
      case 'template': {
        const loaded = template && template !== 'loading' ? template : null;
        const custom = typeof value === 'string';
        return <View key={field.key} style={styles.field}>
          {label(field)}
          <TextInput {...input} accessibilityLabel={field.label} multiline style={[styles.input, styles.mono, { minHeight: 110, maxHeight: 260, textAlignVertical: 'top' }]}
            editable={!!loaded} value={custom ? value : loaded?.chat_template ?? ''}
            placeholder={!loaded ? 'Loading GGUF template…' : loaded.source === 'unsupported' ? 'Not available for this model format'
              : loaded.source === 'missing' ? 'No tokenizer.chat_template in this GGUF' : 'GGUF-bundled template'}
            onChangeText={(next) => set(field.key, next === '' || next === loaded?.chat_template ? null : next)} />
          <Text style={styles.listMeta}>{custom ? 'Custom override. It restarts the model when saved.'
            : !loaded ? 'Loading…' : loaded.source === 'gguf' ? 'Using the template bundled in the GGUF.'
              : loaded.source === 'unsupported' ? 'Chat templates are only read from GGUF files.' : 'This GGUF has no embedded chat template.'}</Text>
          {custom ? <Action label="Reset to bundled" quiet onPress={() => set(field.key, null)} /> : null}
        </View>;
      }
      case 'loras': case 'control_nets':
        return bindings(field);
    }
  }

  /** LoRAs and ControlNets already on the host, bound to this model with a weight each. */
  function bindings(field: HostField) {
    const lora = field.type === 'loras';
    const weight = lora ? 'scale' : 'strength';
    const bound = (Array.isArray(draft[field.key]) ? draft[field.key] : []) as (LoraBinding & ControlNetBinding)[];
    const wantedEngine = kind === 'image' || kind === 'video' ? 'stable-diffusion.cpp' : engine;
    const compatible = (adapters ?? []).filter((adapter) => adapter.kind === (lora ? 'lora' : 'controlnet') && adapter.engines.includes(wantedEngine));
    const unused = compatible.filter((adapter) => !bound.some((binding) => binding.adapter_id === adapter.id));
    const full = bound.length >= (lora ? (field.single ? 1 : 16) : 1);
    const change = (index: number, patch: object) => set(field.key, bound.map((binding, at) => at === index ? { ...binding, ...patch } : binding));
    const weightField: NumberField = { type: 'number', key: weight, label: lora ? 'Scale' : 'Strength', decimal: true,
      ...(lora ? { min: -4, max: 4 } : { min: 0, max: 2 }) };
    return <View key={field.key} style={styles.field}>
      {bound.map((binding, index) => <View key={binding.adapter_id} style={[styles.card, { backgroundColor: palette.raised }]}>
        <View style={[styles.row, { justifyContent: 'space-between' }]}>
          <Text style={[styles.body, styles.flex]}>{adapters?.find((adapter) => adapter.id === binding.adapter_id)?.name ?? binding.adapter_id}</Text>
          <Switch accessibilityLabel={`Use ${binding.adapter_id}`} value={binding.enabled !== false}
            onValueChange={(enabled) => change(index, { enabled })} />
        </View>
        <Text style={styles.label}>{weightField.label}</Text>
        {numberInput({ ...weightField, inherited: 1 }, binding[weight], `${field.key}.${binding.adapter_id}`,
          (next) => change(index, { [weight]: next ?? 1 }))}
        {lora ? null : <>
          <Text style={styles.label}>Control image</Text>
          <TextInput {...input} accessibilityLabel="Control image" style={styles.input} placeholder={`Path to an image on ${hostName}`}
            value={binding.image_path ?? ''} onChangeText={(next) => change(index, { image_path: next || null })} />
          <View style={[styles.row, { justifyContent: 'space-between' }]}>
            <Text style={[styles.listMeta, styles.flex]}>Run on the CPU, keeping VRAM for the main model</Text>
            <Switch accessibilityLabel="Run on the CPU" value={!!binding.cpu} onValueChange={(cpu) => change(index, { cpu })} />
          </View>
        </>}
        <Action label="Remove" quiet danger onPress={() => {
          setBad((current) => ({ ...current, [`${field.key}.${binding.adapter_id}`]: false }));
          set(field.key, bound.filter((_, at) => at !== index));
        }} />
      </View>)}
      {adapters === null ? <Busy inline label={`Loading adapters on ${hostName}…`} />
        : !compatible.length && !bound.length ? <Text style={styles.listMeta}>
          No {lora ? 'LoRA' : 'ControlNet'} for this model is installed on {hostName}. Add one from the desktop app, then choose it here.</Text>
          : unused.length && !full ? <Action label={lora ? 'Add LoRA' : 'Add ControlNet'} quiet onPress={() => setPicker({
            title: lora ? 'Add LoRA' : 'Add ControlNet', current: '', choices: unused.map((adapter) => ({ value: adapter.id, label: adapter.name })),
            onPick: (id) => set(field.key, [...bound, lora ? { adapter_id: id, scale: 1, enabled: true }
              : { adapter_id: id, strength: 1, cpu: false, enabled: true }]),
          })} /> : null}
      {field.single && lora ? <Text style={styles.listMeta}>MLX loads one adapter at a time.</Text> : null}
    </View>;
  }

  return <KeyboardScreen>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back" onPress={leave} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>Configure {name}</Text>
    </View>
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      <Text style={styles.listMeta}>{engineLabel(engine)} · {KIND_BLURB[kind]}</Text>
      <Text style={styles.listMeta}>
        Saved on {hostName} as this model’s defaults, for every device that uses it. A field left empty follows the host’s global setting.
      </Text>
      {groups.map((group) => {
        const shown = isOpen(group);
        const count = groupCount(group, draft);
        return <View key={group.title} style={styles.card}>
          <Pressable accessibilityRole="button" accessibilityState={{ expanded: shown }} style={[styles.row, { justifyContent: 'space-between', minHeight: 36 }]}
            onPress={() => setOpen((current) => ({ ...current, [group.title]: !shown }))}>
            <View style={styles.flex}>
              <Text style={[styles.body, { fontWeight: '600' }]}>{group.title}</Text>
              {group.summary || count ? <Text style={styles.listMeta}>
                {[group.summary, count ? `${count} set` : ''].filter(Boolean).join(' · ')}</Text> : null}
            </View>
            <Text style={styles.iconText}>{shown ? '▾' : '▸'}</Text>
          </Pressable>
          {shown ? <>
            {group.fields.map(renderField)}
            {group.note ? <Text style={styles.listMeta}>{group.note}</Text> : null}
          </> : null}
        </View>;
      })}
    </ScrollView>
    <View style={{ paddingHorizontal: 18, paddingVertical: 10, gap: 8, borderTopWidth: 1, borderColor: palette.line }}>
      {error ? <ErrorText message={error} /> : null}
      {invalid ? <Text accessibilityRole="alert" style={styles.listMeta}>Fix the fields marked above before saving.</Text> : null}
      <View style={[styles.row, { justifyContent: 'space-between' }]}>
        <Action label="Reset to defaults" quiet danger disabled={saving || profileIsEmpty(saved)} onPress={reset} />
        <Action label={saving ? 'Saving…' : dirty ? 'Save' : 'Saved'} disabled={!dirty || saving || invalid} onPress={() => void save()} />
      </View>
    </View>
    <Sheet title={picker?.title ?? ''} visible={picker !== null} onClose={() => setPicker(null)}>
      <ScrollView keyboardShouldPersistTaps="handled">
        {picker?.choices.map((choice) => <Pressable key={choice.value} accessibilityRole="button"
          accessibilityState={{ selected: choice.value === picker.current }}
          style={[styles.listItem, choice.value === picker.current && styles.listItemOn]}
          onPress={() => { picker.onPick(choice.value); setPicker(null); }}>
          <Text style={styles.check}>{choice.value === picker.current ? '✓' : ''}</Text>
          <Text style={styles.listText}>{choice.label}</Text>
        </Pressable>)}
      </ScrollView>
    </Sheet>
  </KeyboardScreen>;
}
