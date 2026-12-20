import { Check, ChevronDown, ChevronRight, Wrench, X, type LucideIcon } from 'lucide-react-native';
import { useEffect, useMemo, useRef, useState, type ComponentPropsWithRef, type ReactNode } from 'react';
import {
  ActivityIndicator, Dimensions, Image, Keyboard, KeyboardAvoidingView, LayoutAnimation, Modal, Platform, Pressable, SafeAreaView, StatusBar, StyleSheet, Text,
  TextInput as NativeTextInput, useWindowDimensions, View,
} from 'react-native';
import { keyboardInset } from './navigation.ts';
import { useTheme, type Palette } from './theme.ts';

export { errorText } from './errors.ts';

/** Dragging a list puts the keyboard away; on iOS it follows the finger. */
export const dragDismiss = Platform.OS === 'ios' ? 'interactive' : 'on-drag';

const androidTop = Platform.OS === 'android' ? (StatusBar.currentHeight ?? 24) : 0;
// Android draws edge to edge; this clears the gesture bar at the bottom of the screen.
const androidBottom = Platform.OS === 'android' ? 26 : 0;
/** Top-bar text stops growing here, so a large system font cannot push the bar's buttons off screen. */
export const barTextScale = 1.3;

const makeStyles = (p: Palette) => StyleSheet.create({
  safe: { flex: 1, backgroundColor: p.bg, paddingTop: androidTop },
  container: { flex: 1, paddingBottom: androidBottom },
  topBar: {
    backgroundColor: p.panel,
    flexDirection: 'row', alignItems: 'center', gap: 6, paddingHorizontal: 8, paddingVertical: 6,
    borderBottomWidth: StyleSheet.hairlineWidth, borderColor: p.line,
  },
  topTitle: { flex: 1, fontSize: 16, fontWeight: '600', color: p.text },
  iconButton: { minWidth: 44, minHeight: 44, alignItems: 'center', justifyContent: 'center', borderRadius: 10, paddingHorizontal: 8 },
  accentRing: { padding: 3, borderRadius: 16, borderWidth: 2 },
  accentSwatch: { width: 22, height: 22, borderRadius: 11 },
  chip: {
    maxWidth: 190, flexDirection: 'row', alignItems: 'center', borderRadius: 9, gap: 6, borderWidth: 1, borderColor: p.line,
    backgroundColor: p.panel, paddingHorizontal: 10, paddingVertical: 7, minHeight: 36,
  },
  chipText: { flexShrink: 1, fontSize: 13, fontWeight: '600', color: p.soft },
  brand: { fontSize: 27, fontWeight: '800', color: p.accent },
  subtitle: { fontSize: 14, color: p.muted, marginTop: 2 },
  header: { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 18, paddingVertical: 16 },
  drawerTitle: { fontSize: 19, fontWeight: '700', color: p.text },
  drawerLinks: { flexDirection: 'row', flexWrap: 'wrap', padding: 8, borderTopWidth: StyleSheet.hairlineWidth, borderColor: p.line },
  drawerLink: { width: '50%', minHeight: 44, paddingHorizontal: 10, paddingVertical: 6, borderRadius: 8,
    flexDirection: 'row', alignItems: 'center', gap: 8 },
  drawerLabel: { flex: 1, fontSize: 14, fontWeight: '500', color: p.text },
  drawerItem: { marginHorizontal: 8, marginVertical: 2, borderRadius: 9 },
  modelPicker: { maxWidth: '43%', backgroundColor: p.raised },
  panel: { padding: 18, gap: 12, width: '100%', maxWidth: 640, alignSelf: 'center' },
  heading: { fontSize: 22, fontWeight: '700', color: p.text },
  body: { fontSize: 16, lineHeight: 23, color: p.text },
  label: { fontSize: 13, fontWeight: '600', color: p.muted },
  section: { fontSize: 12, fontWeight: '700', color: p.muted, textTransform: 'uppercase', letterSpacing: 0.6, marginTop: 10 },
  error: { padding: 10, color: p.danger, backgroundColor: p.dangerSoft, borderRadius: 8, overflow: 'hidden' },
  inline: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  row: { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 8 },
  distributed: { justifyContent: 'space-between' },
  settingsHeader: { justifyContent: 'space-between', minHeight: 44 },
  settingsTitle: { fontWeight: '600' },
  settingsFooter: { paddingHorizontal: 18, paddingVertical: 10, gap: 8, borderTopWidth: 1, borderColor: p.line },
  raisedCard: { backgroundColor: p.raised },
  selectedCard: { borderColor: p.accent },
  button: {
    borderRadius: 10, backgroundColor: p.accent, paddingHorizontal: 14, paddingVertical: 11, minHeight: 44,
    alignItems: 'center', justifyContent: 'center',
  },
  buttonText: { color: p.onAccent, fontWeight: '700', fontSize: 15 },
  quiet: { backgroundColor: p.raised, borderWidth: 1, borderColor: p.line },
  quietText: { color: p.text, fontWeight: '600', fontSize: 15 },
  dangerText: { color: p.danger, fontWeight: '600', fontSize: 15 },
  disabled: { opacity: 0.45 },
  input: {
    borderWidth: 1, borderColor: p.line, borderRadius: 10, padding: 11, color: p.text,
    backgroundColor: p.panel, fontSize: 16,
  },
  field: { gap: 5 },
  invite: { minHeight: 66, textAlignVertical: 'top' },
  camera: { height: 330, overflow: 'hidden', borderRadius: 12 },
  flex: { flex: 1 },
  messages: { paddingHorizontal: 14, paddingVertical: 12, gap: 14, width: '100%', maxWidth: 820, alignSelf: 'center' },
  userBubble: {
    alignSelf: 'flex-end', maxWidth: '88%', borderRadius: 16, paddingHorizontal: 13, paddingVertical: 9,
    backgroundColor: p.raised, borderWidth: 1, borderColor: p.line,
  },
  assistant: { gap: 6 },
  accessPanel: { flexGrow: 1, justifyContent: 'center', paddingBottom: 18 + androidBottom },
  empty: { flex: 1, alignItems: 'center', justifyContent: 'center', gap: 8, padding: 30 },
  emptyText: { fontSize: 15, color: p.muted, textAlign: 'center' },
  composer: {
    flexDirection: 'row', alignItems: 'flex-end', gap: 4, margin: 10, padding: 6, borderRadius: 15,
    width: '94%', maxWidth: 820, alignSelf: 'center',
    borderWidth: 1, borderColor: p.line, backgroundColor: p.panel,
  },
  composeInput: { flex: 1, minHeight: 40, maxHeight: 130, fontSize: 16, color: p.text, paddingHorizontal: 8, paddingVertical: 8 },
  send: { width: 40, height: 40, borderRadius: 11, alignItems: 'center', justifyContent: 'center', backgroundColor: p.accent },
  status: { flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 16, paddingBottom: 2 },
  statusText: { flexShrink: 1, fontSize: 12, color: p.muted },
  busy: { flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 10, paddingVertical: 6 },
  backdrop: { flex: 1, backgroundColor: p.overlay, flexDirection: 'row' },
  drawer: {
    width: '82%', maxWidth: 340, backgroundColor: p.panel, borderRightWidth: 1, borderColor: p.line,
    paddingTop: androidTop, paddingBottom: androidBottom,
  },
  sheetBackdrop: { flex: 1, backgroundColor: p.overlay, justifyContent: 'flex-end' },
  sheet: {
    maxHeight: '80%', width: '100%', maxWidth: 640, alignSelf: 'center', backgroundColor: p.panel, borderTopLeftRadius: 18, borderTopRightRadius: 18,
    borderWidth: 1, borderColor: p.line, paddingBottom: 18 + androidBottom,
  },
  sheetHead: { flexDirection: 'row', alignItems: 'center', paddingHorizontal: 18, paddingTop: 14, paddingBottom: 6 },
  listItem: { flexDirection: 'row', alignItems: 'center', gap: 10, paddingHorizontal: 18, paddingVertical: 12, minHeight: 48 },
  listItemOn: { backgroundColor: p.accentSoft },
  listText: { flex: 1, fontSize: 15, color: p.text },
  listMeta: { fontSize: 12, color: p.muted },
  segment: { flexDirection: 'row', borderRadius: 10, borderWidth: 1, borderColor: p.line, overflow: 'hidden' },
  segmentItem: { flex: 1, paddingVertical: 10, minHeight: 44, alignItems: 'center', justifyContent: 'center', backgroundColor: p.panel },
  segmentOn: { backgroundColor: p.accentSoft },
  segmentText: { fontSize: 14, fontWeight: '600', color: p.soft },
  segmentTextOn: { color: p.accent },
  mono: { color: p.soft, fontSize: 12, fontFamily: Platform.OS === 'ios' ? 'Menlo' : 'monospace' },
  card: { borderRadius: 9, borderWidth: 1, borderColor: p.line, backgroundColor: p.panel, padding: 12, gap: 8 },
  track: { height: 6, borderRadius: 3, backgroundColor: p.line, overflow: 'hidden' },
  trackFill: { height: '100%', backgroundColor: p.accent },
});

export type Styles = ReturnType<typeof makeStyles>;

export function useStyles(): Styles {
  const palette = useTheme();
  return useMemo(() => makeStyles(palette), [palette]);
}

export function TextInput({ style, ...props }: ComponentPropsWithRef<typeof NativeTextInput>) {
  const palette = useTheme();
  const styles = useStyles();
  return <NativeTextInput
    style={style ?? styles.input}
    placeholderTextColor={palette.muted}
    keyboardAppearance={palette.dark ? 'dark' : 'light'}
    selectionColor={Platform.OS === 'ios' ? palette.accent : `${palette.accent}47`}
    selectionHandleColor={palette.accent}
    cursorColor={palette.accent}
    underlineColorAndroid="transparent"
    {...props}
  />;
}

export function Action({ label, onPress, disabled, quiet = false, danger = false }: {
  label: string; onPress: () => void; disabled?: boolean; quiet?: boolean; danger?: boolean;
}) {
  const styles = useStyles();
  return <Pressable accessibilityRole="button" accessibilityState={{ disabled: !!disabled }} disabled={disabled} onPress={onPress}
    style={({ pressed }) => [styles.button, (quiet || danger) && styles.quiet, pressed && { opacity: 0.75 }, disabled && styles.disabled]}>
    <Text style={danger ? styles.dangerText : quiet ? styles.quietText : styles.buttonText}>{label}</Text>
  </Pressable>;
}

/** Messages waiting for the running reply to end; tapping one takes it out of the queue. */
export function Queued({ messages, onRemove, onSendNow }: { onSendNow?: (index: number) => void; messages: string[]; onRemove: (index: number) => void }) {
  const styles = useStyles();
  return <>{messages.map((text, index) => <View key={index}><Pressable accessibilityRole="button"
    accessibilityLabel={`Queued message: ${text}. Remove`} style={{ gap: 4 }} onPress={() => onRemove(index)}>
    <View style={[styles.userBubble, styles.disabled]}><Text style={styles.body}>{text}</Text></View>
    <Text style={[styles.listMeta, { alignSelf: 'flex-end' }]}>Queued · tap to remove</Text>
  </Pressable>
    {onSendNow && <Action quiet label="Send now" onPress={() => onSendNow(index)} />}
  </View>)}</>;
}

/** A model's reasoning, folded to one line until it is opened. */
export function Reasoning({ text, live = false }: { text: string; live?: boolean }) {
  const styles = useStyles();
  const [open, setOpen] = useState(false);
  const trimmed = text.trim();
  if (!trimmed) return null;
  return <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }}
    accessibilityLabel={live ? 'Reasoning, in progress' : 'Reasoning'} style={styles.card} onPress={() => setOpen(!open)}>
    <View style={styles.inline}>
      <Glyph icon={open ? ChevronDown : ChevronRight} size={14} />
      <Text style={styles.listMeta}>{live ? 'Reasoning…' : 'Reasoning'}</Text>
    </View>
    <Text selectable={open} numberOfLines={open ? undefined : 2} style={[styles.listMeta, { fontStyle: 'italic' }]}>
      {open ? trimmed : trimmed.replace(/\s+/g, ' ').slice(live ? -160 : 0)}</Text>
  </Pressable>;
}

export function ToolBar({ label, count, children }: { label: string; count: number; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const styles = useStyles();
  const palette = useTheme();
  const Chevron = open ? ChevronDown : ChevronRight;
  return <View>
    <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} onPress={() => setOpen(!open)}
      style={[styles.row, { minHeight: 40, flexWrap: 'nowrap' }]}>
      <Wrench size={16} color={palette.soft} />
      <Text numberOfLines={1} style={[styles.listMeta, styles.flex]}>{label} · {count} {count === 1 ? 'call' : 'calls'}</Text>
      <Chevron size={18} color={palette.soft} />
    </Pressable>
    {open ? children : null}
  </View>;
}

export function Glyph({ icon: Icon, size = 18, color }: { icon: LucideIcon; size?: number; color?: string }) {
  const palette = useTheme();
  return <Icon accessible={false} size={size} strokeWidth={1.8} color={color ?? palette.soft} />;
}

export function SelectionMark({ selected }: { selected: boolean }) {
  const palette = useTheme();
  return <View style={{ width: 18 }}>{selected ? <Glyph icon={Check} color={palette.accent} /> : null}</View>;
}

export function IconButton({ icon: Icon, label, onPress, disabled }: {
  icon: LucideIcon; label: string; onPress: () => void; disabled?: boolean;
}) {
  const styles = useStyles();
  return <Pressable accessibilityRole="button" accessibilityLabel={label} disabled={disabled} onPress={onPress}
    accessibilityState={{ disabled: !!disabled }} hitSlop={4} style={({ pressed }) => [styles.iconButton, pressed && styles.raisedCard, disabled && styles.disabled]}>
    <Glyph icon={Icon} size={21} />
  </Pressable>;
}

/**
 * Android draws edge to edge and does not resize the window for the keyboard, so screens pad
 * themselves by this much. iOS is handled by KeyboardAvoidingView and always gets `resting`.
 */
function useKeyboardInset(resting: number): number {
  const { height } = useWindowDimensions();
  const [top, setTop] = useState<number | null>(null);
  useEffect(() => {
    if (Platform.OS !== 'android') return undefined;
    const shown = Keyboard.addListener('keyboardDidShow', (event) => setTop(event.endCoordinates.screenY));
    const hidden = Keyboard.addListener('keyboardDidHide', () => setTop(null));
    return () => { shown.remove(); hidden.remove(); };
  }, []);
  return keyboardInset(height, top, resting);
}

/**
 * A full screen whose content stays above the keyboard on both platforms. On iOS the screen sits inside the
 * safe area, which KeyboardAvoidingView does not account for (it left the composer under the keyboard), so the
 * padding is the overlap between the keyboard and where this view really is on screen.
 */
export function KeyboardScreen({ children }: { children: ReactNode }) {
  const styles = useStyles();
  const android = useKeyboardInset(androidBottom);
  const view = useRef<View>(null);
  const [ios, setIos] = useState(0);
  useEffect(() => {
    if (Platform.OS !== 'ios') return undefined;
    const moved = Keyboard.addListener('keyboardWillChangeFrame', (event) => {
      view.current?.measureInWindow((_x, y, _width, height) => {
        if (event.duration) {
          LayoutAnimation.configureNext({
            duration: event.duration, update: { duration: event.duration, type: LayoutAnimation.Types.keyboard },
          });
        }
        // A hidden screen measures as empty and must not pad itself.
        const { screenY, height: keyboard, width } = event.endCoordinates;
        const screen = Dimensions.get('screen');
        // With Prefer Cross-Fade Transitions iOS reports the top as 0.
        const top = screenY || screen.height - keyboard;
        // Only a keyboard docked to the bottom of the display takes room: a floating iPad one is narrower than the
        // display and an undocked one ends above its bottom edge. The frame is in display coordinates.
        const docked = keyboard > 0 && width >= screen.width - 1 && top + keyboard >= screen.height - 1;
        setIos(height && docked ? keyboardInset(y + height, top, 0) : 0);
      });
    });
    return () => moved.remove();
  }, []);
  return <View ref={view} style={[styles.container, { paddingBottom: Platform.OS === 'ios' ? ios : android }]}>{children}</View>;
}

/** A spinner with the words for what is happening, announced to screen readers. */
export function Busy({ label, inline = false }: { label: string; inline?: boolean }) {
  const styles = useStyles();
  const palette = useTheme();
  return <View accessible accessibilityRole="progressbar" accessibilityLabel={label} accessibilityLiveRegion="polite"
    style={inline ? styles.status : styles.busy}>
    <ActivityIndicator size="small" color={palette.accent} />
    <Text style={inline ? styles.statusText : styles.emptyText}>{label}</Text>
  </View>;
}

/** An error message, announced when it appears. */
export function ErrorText({ message, style }: { message: string; style?: object }) {
  const styles = useStyles();
  return <Text selectable accessibilityRole="alert" accessibilityLiveRegion="assertive" style={[styles.error, style]}>{message}</Text>;
}

/** Bottom sheet for pickers, the mobile stand-in for the desktop's popovers. */
export function Sheet({ title, visible, onClose, onDismiss, children }: {
  title: string; visible: boolean; onClose: () => void; onDismiss?: () => void; children: ReactNode;
}) {
  const styles = useStyles();
  const inset = useKeyboardInset(0);
  useEffect(() => { if (visible) Keyboard.dismiss(); }, [visible]);
  return <Modal transparent visible={visible} animationType="slide" onRequestClose={onClose} onDismiss={onDismiss}>
    <KeyboardAvoidingView behavior={Platform.OS === 'ios' ? 'padding' : undefined} style={[styles.flex, { paddingBottom: inset }]}>
    <View style={styles.sheetBackdrop}>
      <Pressable style={StyleSheet.absoluteFill} onPress={onClose} accessibilityLabel={`Close ${title}`} />
      <View accessibilityViewIsModal style={styles.sheet}>
        <View style={styles.sheetHead}>
          <Text accessibilityRole="header" style={[styles.heading, styles.flex]}>{title}</Text>
          <IconButton icon={X} label="Close" onPress={onClose} />
        </View>
        {children}
      </View>
    </View>
    </KeyboardAvoidingView>
  </Modal>;
}

export function Screen({ children }: { children: ReactNode }) {
  const styles = useStyles();
  const palette = useTheme();
  return <SafeAreaView style={styles.safe}>
    <StatusBar barStyle={palette.dark ? 'light-content' : 'dark-content'} backgroundColor={palette.bg} />
    {children}
  </SafeAreaView>;
}

export function DrawerHeader({ subtitle }: { subtitle: string }) {
  const styles = useStyles();
  return <View style={styles.header}>
    <Image accessible={false} source={require('../../../assets/brazier-icon.png')} style={{ width: 40, height: 40, borderRadius: 10 }} />
    <View style={styles.flex}>
      <Text accessibilityRole="header" style={styles.drawerTitle}>Brazier</Text>
      <Text numberOfLines={1} style={styles.subtitle}>{subtitle}</Text>
    </View>
  </View>;
}

export function DrawerLink({ icon, label, onPress, disabled, count = 0 }: {
  icon: LucideIcon; label: string; onPress: () => void; disabled?: boolean; count?: number;
}) {
  const styles = useStyles();
  const palette = useTheme();
  return <Pressable accessibilityRole="button" accessibilityState={{ disabled: !!disabled }} disabled={disabled}
    onPress={onPress} style={({ pressed }) => [styles.drawerLink, pressed && styles.raisedCard, disabled && styles.disabled]}>
    <Glyph icon={icon} size={18} />
    <Text style={styles.drawerLabel}>{label}</Text>
    {count > 0 ? <Text style={{ color: palette.onAccent, backgroundColor: palette.accent, overflow: 'hidden',
      fontSize: 11, fontWeight: '700', borderRadius: 10, paddingHorizontal: 6, lineHeight: 20 }}>{count}</Text> : null}
  </Pressable>;
}
