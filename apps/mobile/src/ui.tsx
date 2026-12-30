import { ArrowDown, ArrowUp, Check, ChevronDown, ChevronLeft, ChevronRight, Square, Wrench, X, type LucideIcon } from 'lucide-react-native';
import { Children, createContext, Fragment, useContext, useEffect, useMemo, useRef, useState, type ComponentPropsWithRef, type ReactNode } from 'react';
import {
  AccessibilityInfo, ActivityIndicator, Animated, BackHandler, Dimensions, Easing, Image, Keyboard, KeyboardAvoidingView, LayoutAnimation, Modal, PanResponder, Platform,
  Pressable, SafeAreaView, ScrollView, StatusBar, StyleSheet, Text,
  TextInput as NativeTextInput, useWindowDimensions, View, type ScrollViewProps,
} from 'react-native';
import { createBottomFollower } from './bottomFollower.ts';
import { keyboardInset } from './navigation.ts';
import { lifted, ThemeContext, useTheme, type Palette } from './theme.ts';

export { errorText } from './errors.ts';

/** Dragging a list puts the keyboard away; on iOS it follows the finger. */
export const dragDismiss = Platform.OS === 'ios' ? 'interactive' : 'on-drag';

// Android insets are already handled here, including on edge-to-edge screens.
const SafeContainer = Platform.OS === 'ios' ? SafeAreaView : View;
const androidTop = Platform.OS === 'android' ? (StatusBar.currentHeight ?? 24) : 0;
// Android draws edge to edge; this clears the gesture bar at the bottom of the screen.
const androidBottom = Platform.OS === 'android' ? 26 : 0;
// Absolute overlays do not inherit their screen's keyboard padding.
const ScreenInset = createContext(androidBottom);
export const useKeyboardRaised = () => useContext(ScreenInset) > androidBottom;
/** Top-bar text stops growing here, so a large system font cannot push the bar's buttons off screen. */
export const barTextScale = 1.3;

const makeStyles = (p: Palette) => StyleSheet.create({
  safe: { flex: 1, backgroundColor: p.bg, paddingTop: androidTop },
  container: { flex: 1, paddingBottom: androidBottom },
  topBar: {
    backgroundColor: p.bg, minHeight: 52,
    flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 12, paddingVertical: 4,
  },
  topCenter: { flex: 1, minHeight: 44, alignItems: 'center', justifyContent: 'center' },
  topTitle: { fontSize: 16, fontWeight: '600', color: p.text, textAlign: 'center' },
  topSubtitle: { flexShrink: 1, fontSize: 12.5, fontWeight: '500', color: p.muted },
  iconButton: { minWidth: 40, minHeight: 40, alignItems: 'center', justifyContent: 'center', borderRadius: 20 },
  iconButtonFilled: { backgroundColor: p.card },
  accentRing: { padding: 3, borderRadius: 18, borderWidth: 2 },
  accentSwatch: { width: 26, height: 26, borderRadius: 13 },
  chip: {
    maxWidth: 220, flexDirection: 'row', alignItems: 'center', borderRadius: 18, gap: 6, borderWidth: 1, borderColor: 'transparent',
    backgroundColor: p.fill, paddingHorizontal: 12, paddingVertical: 7, minHeight: 36,
  },
  chipOn: { backgroundColor: p.accentSoft, borderColor: p.accent },
  chipText: { flexShrink: 1, fontSize: 14, fontWeight: '500', color: p.soft },
  brand: { fontSize: 28, fontWeight: '700', letterSpacing: -0.4, color: p.text },
  subtitle: { fontSize: 14, color: p.muted, marginTop: 2 },
  panel: { paddingHorizontal: 16, paddingTop: 8, paddingBottom: 32, gap: 14, width: '100%', maxWidth: 640, alignSelf: 'center' },
  heading: { fontSize: 21, fontWeight: '700', letterSpacing: -0.2, color: p.text },
  body: { fontSize: 16, lineHeight: 23, color: p.text },
  label: { fontSize: 13, fontWeight: '600', color: p.muted },
  section: { fontSize: 13, fontWeight: '600', color: p.muted, marginTop: 10, paddingHorizontal: 4 },
  error: { paddingHorizontal: 14, paddingVertical: 11, fontSize: 14, lineHeight: 20, color: p.danger, backgroundColor: p.dangerSoft, borderRadius: 14, overflow: 'hidden' },
  inline: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  row: { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: 8 },
  distributed: { justifyContent: 'space-between' },
  settingsHeader: { justifyContent: 'space-between', minHeight: 44 },
  settingsPanel: { gap: 22 },
  settingsGroup: { gap: 7 },
  settingsCard: { gap: 14 },
  settingsTitle: { fontWeight: '600' },
  settingsFooter: { paddingHorizontal: 16, paddingTop: 12, paddingBottom: 4, gap: 8, borderTopWidth: StyleSheet.hairlineWidth, borderColor: p.line },
  raisedCard: { backgroundColor: p.fill },
  selectedCard: { borderColor: p.accent },
  button: {
    flexDirection: 'row', gap: 8, borderRadius: 14, backgroundColor: p.accent, paddingHorizontal: 18, paddingVertical: 12, minHeight: 48,
    alignItems: 'center', justifyContent: 'center',
  },
  buttonSmall: { alignSelf: 'flex-start', borderRadius: 18, paddingHorizontal: 14, paddingVertical: 7, minHeight: 36 },
  buttonText: { color: p.onAccent, fontWeight: '600', fontSize: 16 },
  buttonTextSmall: { fontSize: 14 },
  quiet: { backgroundColor: p.fill },
  quietText: { color: p.text, fontWeight: '600', fontSize: 16 },
  dangerButton: { backgroundColor: p.dangerSoft },
  dangerText: { color: p.danger, fontWeight: '600', fontSize: 16 },
  disabled: { opacity: 0.4 },
  input: {
    borderRadius: 13, paddingHorizontal: 14, paddingVertical: 12, minHeight: 46, color: p.text, backgroundColor: p.fill, fontSize: 16,
  },
  field: { gap: 6 },
  invite: { minHeight: 84, textAlignVertical: 'top' },
  camera: { height: 330, overflow: 'hidden', borderRadius: 20 },
  flex: { flex: 1 },
  messages: { paddingHorizontal: 16, paddingTop: 8, paddingBottom: 20, gap: 18, width: '100%', maxWidth: 820, alignSelf: 'center' },
  userBubble: {
    alignSelf: 'flex-end', maxWidth: '86%', borderRadius: 20, paddingHorizontal: 15, paddingVertical: 10, backgroundColor: p.fill,
  },
  assistant: { gap: 10 },
  accessPanel: { flexGrow: 1, justifyContent: 'center', paddingBottom: 18 + androidBottom },
  empty: { flexGrow: 1, alignItems: 'center', justifyContent: 'center', gap: 10, padding: 32 },
  emptyText: { fontSize: 15, lineHeight: 21, color: p.muted, textAlign: 'center' },
  composer: {
    marginHorizontal: 10, marginTop: 6, marginBottom: 8, borderRadius: 26, maxWidth: 820,
    backgroundColor: p.card, borderWidth: StyleSheet.hairlineWidth, borderColor: p.dark ? p.thumb : p.line,
  },
  composerBar: { flexDirection: 'row', alignItems: 'center', gap: 4, paddingHorizontal: 7, paddingBottom: 7 },
  composeInput: { minHeight: 46, maxHeight: 150, fontSize: 17, lineHeight: 22, color: p.text, paddingHorizontal: 16, paddingTop: 13, paddingBottom: 9 },
  send: { width: 38, height: 38, borderRadius: 19, alignItems: 'center', justifyContent: 'center', backgroundColor: p.accent },
  sendOff: { backgroundColor: p.fill },
  status: { flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 20, paddingVertical: 4 },
  statusText: { flexShrink: 1, fontSize: 13, color: p.muted },
  strip: {
    flexDirection: 'row', alignItems: 'center', gap: 9, marginHorizontal: 12, marginTop: 4, paddingHorizontal: 13, paddingVertical: 8, borderRadius: 13,
    backgroundColor: p.card,
  },
  busy: { flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 10, paddingVertical: 6 },
  drawer: { position: 'absolute', top: 0, bottom: 0, left: 0 },
  sheetBackdrop: { flex: 1, justifyContent: 'flex-end' },
  sheet: {
    maxHeight: '86%', width: '100%', maxWidth: 640, alignSelf: 'center', backgroundColor: p.dark ? '#111113' : p.bg,
    borderTopLeftRadius: 28, borderTopRightRadius: 28, paddingBottom: androidBottom, overflow: 'hidden',
  },
  sheetBody: { paddingHorizontal: 16, paddingBottom: 4, gap: 14 },
  grabber: { alignSelf: 'center', width: 36, height: 5, borderRadius: 3, marginTop: 8, backgroundColor: p.track },
  sheetHead: { flexDirection: 'row', alignItems: 'center', gap: 8, paddingLeft: 20, paddingRight: 12, paddingTop: 6, paddingBottom: 8 },
  listItem: { flexDirection: 'row', alignItems: 'center', gap: 12, paddingHorizontal: 20, paddingVertical: 11, minHeight: 50 },
  listItemOn: { backgroundColor: p.accentSoft },
  listText: { flex: 1, fontSize: 16, color: p.text },
  listMeta: { fontSize: 13, lineHeight: 18, color: p.muted },
  segment: { flexDirection: 'row', borderRadius: 12, padding: 3, gap: 2, backgroundColor: p.fill },
  segmentItem: { flex: 1, paddingVertical: 7, paddingHorizontal: 6, minHeight: 36, borderRadius: 9, alignItems: 'center', justifyContent: 'center' },
  segmentOn: { backgroundColor: p.thumb },
  segmentText: { fontSize: 14, fontWeight: '500', color: p.soft },
  segmentTextOn: { color: p.text, fontWeight: '600' },
  mono: { color: p.soft, fontSize: 12.5, lineHeight: 18, fontFamily: Platform.OS === 'ios' ? 'Menlo' : 'monospace' },
  code: { backgroundColor: p.fill, borderRadius: 10, padding: 11, overflow: 'hidden' },
  card: { borderRadius: 18, borderWidth: 1, borderColor: 'transparent', backgroundColor: p.card, padding: 15, gap: 9 },
  group: { borderRadius: 18, backgroundColor: p.card, overflow: 'hidden' },
  groupRow: { flexDirection: 'row', alignItems: 'center', gap: 12, minHeight: 52, paddingHorizontal: 15, paddingVertical: 10 },
  separator: { height: StyleSheet.hairlineWidth, backgroundColor: p.dark ? p.thumb : p.line, marginLeft: 15 },
  badge: { overflow: 'hidden', borderRadius: 9, paddingHorizontal: 7, paddingVertical: 2, fontSize: 12, fontWeight: '600' },
  track: { height: 6, borderRadius: 3, backgroundColor: p.fill, overflow: 'hidden' },
  trackFill: { height: '100%', borderRadius: 3, backgroundColor: p.accent },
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

export function Action({ label, onPress, disabled, icon, quiet = false, danger = false, small = false }: {
  label: string; onPress: () => void; disabled?: boolean; icon?: LucideIcon; quiet?: boolean; danger?: boolean;
  /** A pill as wide as its words, for actions that sit beside each other in a card. */
  small?: boolean;
}) {
  const styles = useStyles();
  const palette = useTheme();
  return <Pressable accessibilityRole="button" accessibilityState={{ disabled: !!disabled }} disabled={disabled} onPress={onPress} hitSlop={small ? 4 : 0}
    style={({ pressed }) => [styles.button, small && styles.buttonSmall, quiet && styles.quiet, danger && styles.dangerButton,
      pressed && { opacity: 0.7 }, disabled && styles.disabled]}>
    {icon ? <Glyph icon={icon} size={small ? 15 : 18} color={danger ? palette.danger : quiet ? palette.text : palette.onAccent} /> : null}
    <Text numberOfLines={2} style={[danger ? styles.dangerText : quiet ? styles.quietText : styles.buttonText, small && styles.buttonTextSmall]}>{label}</Text>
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
    {onSendNow && <View style={{ flexDirection: 'row', justifyContent: 'flex-end', marginTop: 6 }}><Action small quiet label="Send now" onPress={() => onSendNow(index)} /></View>}
  </View>)}</>;
}

/** A model's reasoning, folded to one line until it is opened. */
export function Reasoning({ text, live = false }: { text: string; live?: boolean }) {
  const styles = useStyles();
  const palette = useTheme();
  const [open, toggle] = useTranscriptDetails();
  const trimmed = text.trim();
  if (!trimmed) return null;
  return <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} hitSlop={6}
    accessibilityLabel={live ? 'Reasoning, in progress' : 'Reasoning'} style={{ gap: 6 }} onPress={toggle}>
    <View style={styles.inline}>
      <Text style={[styles.listMeta, { fontSize: 14, fontWeight: '500' }]}>{live ? 'Thinking…' : 'Thought process'}</Text>
      <Glyph icon={open ? ChevronDown : ChevronRight} size={15} color={palette.muted} />
    </View>
    {open || live ? <Text selectable={open} numberOfLines={open ? undefined : 2}
      style={[styles.listMeta, { fontSize: 14, lineHeight: 20, borderLeftWidth: 2, borderColor: palette.thumb, paddingLeft: 12 }]}>
      {open ? trimmed : trimmed.replace(/\s+/g, ' ').slice(-160)}</Text> : null}
  </Pressable>;
}

/** The tools a reply used, one line until it is opened. */
export function ToolBar({ label, count, failed = false, shortcut, children }: {
  label: string; count: number; failed?: boolean; shortcut?: ReactNode; children: ReactNode;
}) {
  const [open, toggle] = useTranscriptDetails();
  const styles = useStyles();
  const palette = useTheme();
  const chip = <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} onPress={toggle} hitSlop={4}
      style={({ pressed }) => [styles.chip, { alignSelf: 'flex-start', maxWidth: '100%', backgroundColor: palette.card }, pressed && styles.raisedCard]}>
      <Glyph icon={Wrench} size={14} color={failed ? palette.danger : palette.muted} />
      <Text numberOfLines={1} style={[styles.chipText, { fontSize: 13 }]}>{label}{count > 1 ? `  ·  ${count} calls` : ''}</Text>
      <Glyph icon={open ? ChevronDown : ChevronRight} size={15} color={palette.muted} />
    </Pressable>;
  return <View style={{ gap: 8 }}>
    {shortcut ? <View style={styles.row}>{chip}{shortcut}</View> : chip}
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

export function IconButton({ icon: Icon, label, onPress, disabled, filled = false, color, size = 21, selected }: {
  icon: LucideIcon; label: string; onPress: () => void; disabled?: boolean; filled?: boolean; color?: string; size?: number;
  /** Set for a button that stays on. */
  selected?: boolean;
}) {
  const styles = useStyles();
  const palette = useTheme();
  return <Pressable accessibilityRole="button" accessibilityLabel={label} disabled={disabled} onPress={onPress}
    accessibilityState={{ disabled: !!disabled, ...(selected === undefined ? {} : { selected }) }} hitSlop={4}
    style={({ pressed }) => [styles.iconButton, filled && styles.iconButtonFilled, selected && styles.listItemOn, pressed && styles.raisedCard, disabled && styles.disabled]}>
    <Glyph icon={Icon} size={size} color={selected ? palette.accent : color} />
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

/** A drag in from the left edge: back on a screen that has a back button, the menu on one that has a menu. Android has its own. */
function useEdgeSwipe(onSwipe?: () => void) {
  const latest = useRef(onSwipe);
  latest.current = onSwipe;
  return useRef(PanResponder.create({
    onMoveShouldSetPanResponderCapture: (_event, { x0, dx, dy }) =>
      Platform.OS === 'ios' && !!latest.current && x0 < 28 && dx > 10 && dx > Math.abs(dy) * 2,
    onPanResponderRelease: (_event, { dx, vx }) => { if (dx > 70 || vx > 0.4) latest.current?.(); },
  })).current.panHandlers;
}

/** A screen reached from another one: its header has a back button, and a drag from the left edge does the same. */
export function Page({ children, onBack }: { children: ReactNode; onBack?: () => void }) {
  const styles = useStyles();
  return <View {...useEdgeSwipe(onBack)} style={styles.container}>{children}</View>;
}

/**
 * A full screen whose content stays above the keyboard on both platforms. On iOS the screen sits inside the
 * safe area, which KeyboardAvoidingView does not account for (it left the composer under the keyboard), so the
 * padding is the overlap between the keyboard and where this view really is on screen.
 */
export function KeyboardScreen({ children, onEdgeSwipe }: { children: ReactNode; onEdgeSwipe?: () => void }) {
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
  const swipe = useEdgeSwipe(onEdgeSwipe);
  const inset = Platform.OS === 'ios' ? ios : android;
  return <View ref={view} {...swipe} style={[styles.container, { paddingBottom: inset }]}>
    <ScreenInset.Provider value={inset}>{children}</ScreenInset.Provider>
  </View>;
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

/** Whether the user asked the system for less motion. Sheets and drawers then appear in place. */
let reduceMotion = false;
void AccessibilityInfo.isReduceMotionEnabled().then((on) => { reduceMotion = on; }, () => undefined);
AccessibilityInfo.addEventListener('reduceMotionChanged', (on) => { reduceMotion = on; });

/** Drives something that slides in and out. `shown` stays true until it has finished leaving. */
function useReveal(open: boolean) {
  const [shown, setShown] = useState(open);
  const progress = useRef(new Animated.Value(0)).current;
  useEffect(() => {
    if (open) setShown(true);
    const animation = Animated.timing(progress, {
      toValue: open ? 1 : 0, duration: reduceMotion ? 1 : open ? 300 : 200, useNativeDriver: true,
      easing: open ? Easing.bezier(0.2, 0.9, 0.3, 1) : Easing.in(Easing.quad),
    });
    animation.start(({ finished }) => { if (finished && !open) setShown(false); });
    return () => animation.stop();
  }, [open, progress]);
  return { shown: shown || open, progress };
}

/** Bottom sheet for pickers, the mobile stand-in for the desktop's popovers. Dragging its head down closes it. */
export function Sheet({ title, visible, onClose, onDismiss, expanded = false, children }: {
  title: string; visible: boolean; onClose: () => void; onDismiss?: () => void; children: ReactNode;
  /** A full-size viewer provides its own toolbar. Keep it mounted when it changes size. */
  expanded?: boolean;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const { height } = useWindowDimensions();
  const inset = useKeyboardInset(0);
  const { shown, progress } = useReveal(visible);
  const drag = useRef(new Animated.Value(0)).current;
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => { if (visible) { Keyboard.dismiss(); drag.setValue(0); } }, [visible, drag]);
  // What the sheet showed is often cleared as it closes; it keeps its last content while it slides away.
  const last = useRef({ title, children });
  if (visible) last.current = { title, children };
  const pan = useRef(PanResponder.create({
    // Taken from the first touch: there is nothing else to press here but Close, which comes first as the deeper view.
    onStartShouldSetPanResponder: () => true,
    onPanResponderMove: (_event, { dy }) => drag.setValue(Math.max(0, dy)),
    onPanResponderRelease: (_event, { dy, vy }) => {
      if (dy > 110 || vy > 0.8) close.current();
      else Animated.spring(drag, { toValue: 0, bounciness: 0, useNativeDriver: true }).start();
    },
    onPanResponderTerminate: () => Animated.spring(drag, { toValue: 0, bounciness: 0, useNativeDriver: true }).start(),
  })).current;
  const surface = useMemo(() => lifted(palette), [palette]);
  return <Modal transparent visible={shown} animationType="none" onRequestClose={onClose} onDismiss={onDismiss}>
    <ThemeContext.Provider value={surface}>
    <KeyboardAvoidingView behavior={Platform.OS === 'ios' ? 'padding' : undefined} style={[styles.flex, { paddingBottom: inset }]}>
      <View pointerEvents={visible ? 'auto' : 'none'} style={styles.sheetBackdrop}>
        <Animated.View style={[StyleSheet.absoluteFill, { backgroundColor: palette.overlay, opacity: progress }]}>
          <Pressable style={styles.flex} onPress={onClose} accessibilityLabel={`Close ${last.current.title}`} />
        </Animated.View>
        <Animated.View accessibilityViewIsModal style={[styles.sheet, expanded && {
          flex: 1, maxWidth: '100%', maxHeight: '100%', borderTopLeftRadius: 0, borderTopRightRadius: 0,
        }, {
          transform: [{ translateY: Animated.add(drag, progress.interpolate({ inputRange: [0, 1], outputRange: [height, 0] })) }],
        }]}>
          {expanded ? <SafeContainer style={{ paddingTop: androidTop }} /> : <View {...pan.panHandlers}>
            <View style={styles.grabber} />
            <View style={styles.sheetHead}>
              <Text accessibilityRole="header" numberOfLines={2} style={[styles.heading, styles.flex]}>{last.current.title}</Text>
              <IconButton filled icon={X} size={18} label="Close" onPress={onClose} />
            </View>
          </View>}
          {last.current.children}
          <SafeContainer><View style={{ height: 12 }} /></SafeContainer>
        </Animated.View>
      </View>
    </KeyboardAvoidingView>
    </ThemeContext.Provider>
  </Modal>;
}

/**
 * The side menu of a workspace. It is part of the screen rather than a modal, so a sheet can open over it and a
 * choice in it can change the screen at once. Its colours run past the safe area to the edges of the display.
 */
export function Drawer({ open, label, onClose, children }: { open: boolean; label: string; onClose: () => void; children: ReactNode }) {
  const styles = useStyles();
  const palette = useTheme();
  const inset = useContext(ScreenInset);
  const { width: screen } = useWindowDimensions();
  const width = Math.min(Math.round(screen * 0.86), 380);
  const { shown, progress } = useReveal(open);
  const drag = useRef(new Animated.Value(0)).current;
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!open) return undefined;
    Keyboard.dismiss();
    drag.setValue(0);
    const back = BackHandler.addEventListener('hardwareBackPress', () => { close.current(); return true; });
    return () => back.remove();
  }, [open, drag]);
  const pan = useRef(PanResponder.create({
    onMoveShouldSetPanResponderCapture: (_event, { dx, dy }) => dx < -10 && -dx > Math.abs(dy) * 2,
    onPanResponderMove: (_event, { dx }) => drag.setValue(Math.min(0, dx)),
    onPanResponderRelease: (_event, { dx, vx }) => {
      if (dx < -70 || vx < -0.5) close.current();
      else Animated.spring(drag, { toValue: 0, bounciness: 0, useNativeDriver: true }).start();
    },
    onPanResponderTerminate: () => Animated.spring(drag, { toValue: 0, bounciness: 0, useNativeDriver: true }).start(),
  })).current;
  if (!shown) return null;
  return <View {...pan.panHandlers} accessibilityViewIsModal pointerEvents={open ? 'auto' : 'none'} style={StyleSheet.absoluteFill}
    onAccessibilityEscape={onClose}>
    <Animated.View style={{ position: 'absolute', top: -120, bottom: -120, left: 0, right: 0, backgroundColor: palette.overlay, opacity: progress }}>
      <Pressable style={styles.flex} accessibilityLabel={`Close ${label}`} onPress={onClose} />
    </Animated.View>
    <Animated.View style={[styles.drawer, { width, paddingBottom: inset, transform: [{ translateX: Animated.add(drag,
      progress.interpolate({ inputRange: [0, 1], outputRange: [-width, 0] })) }] }]}>
      <View style={{ position: 'absolute', top: -120, bottom: -120, left: 0, right: 0, backgroundColor: palette.dark ? '#0d0d0f' : palette.bg }} />
      {children}
    </Animated.View>
  </View>;
}

export function Screen({ children }: { children: ReactNode }) {
  const styles = useStyles();
  const palette = useTheme();
  return <SafeContainer style={styles.safe}>
    <StatusBar barStyle={palette.dark ? 'light-content' : 'dark-content'} backgroundColor={palette.bg} />
    {children}
  </SafeContainer>;
}

/** The bar at the top of every screen: one button on the left, the title in the middle, up to two buttons on the right. */
export function Header({ title, subtitle, onBack, backLabel = 'Back', left, right, onTitle, titleLabel, titleDisabled }: {
  title: string; subtitle?: string; onBack?: () => void; backLabel?: string; left?: ReactNode; right?: ReactNode;
  /** Makes the title a button, with a chevron after the subtitle to say so. */
  onTitle?: () => void; titleLabel?: string; titleDisabled?: boolean;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const words = <>
    {title ? <Text accessibilityRole={onTitle ? undefined : 'header'} numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>{title}</Text> : null}
    {subtitle ? <View style={[styles.inline, { gap: 3 }]}>
      <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topSubtitle}>{subtitle}</Text>
      {onTitle ? <Glyph icon={ChevronDown} size={13} color={palette.muted} /> : null}
    </View> : null}
  </>;
  return <View style={styles.topBar}>
    {onBack ? <IconButton filled icon={ChevronLeft} label={backLabel} onPress={onBack} /> : left ?? <View style={{ width: 40 }} />}
    {onTitle ? <Pressable accessibilityRole="button" accessibilityLabel={titleLabel} accessibilityState={{ disabled: !!titleDisabled }}
      disabled={titleDisabled} onPress={onTitle} style={({ pressed }) => [styles.topCenter, pressed && { opacity: 0.6 }]}>{words}</Pressable>
      : <View style={styles.topCenter}>{words}</View>}
    {right ?? <View style={{ width: 40 }} />}
  </View>;
}

/** Rows on one surface with hairlines between them, under a heading. */
export function Group({ title, footer, children }: { title?: string; footer?: string; children: ReactNode }) {
  const styles = useStyles();
  const rows = Children.toArray(children);
  if (!rows.length) return null;
  return <View style={{ gap: 7 }}>
    {title ? <Text accessibilityRole="header" style={styles.section}>{title}</Text> : null}
    <View style={styles.group}>
      {rows.map((row, index) => <Fragment key={index}>{index ? <View style={styles.separator} /> : null}{row}</Fragment>)}
    </View>
    {footer ? <Text style={[styles.listMeta, { paddingHorizontal: 4 }]}>{footer}</Text> : null}
  </View>;
}

/** One line of a Group. With `onPress` and no `trailing` it ends in a chevron: it leads somewhere. */
export function Row({ icon, title, detail, value, trailing, onPress, disabled, danger = false, checked, label }: {
  icon?: LucideIcon; title: string; detail?: string; value?: string; trailing?: ReactNode; onPress?: () => void;
  disabled?: boolean; danger?: boolean;
  /** Makes the row one choice among several. */
  checked?: boolean; label?: string;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const content = <>
    {icon ? <View style={{ width: 24, alignItems: 'center' }}><Glyph icon={icon} size={20} color={danger ? palette.danger : checked ? palette.accent : palette.soft} /></View> : null}
    <View style={[styles.flex, { gap: 1 }]}>
      <Text style={[styles.listText, { flex: 0 }, danger && { color: palette.danger }]}>{title}</Text>
      {detail ? <Text style={styles.listMeta}>{detail}</Text> : null}
    </View>
    {value ? <Text numberOfLines={1} style={[styles.listMeta, { fontSize: 15, maxWidth: '45%' }]}>{value}</Text> : null}
    {checked ? <Glyph icon={Check} size={19} color={palette.accent} /> : null}
    {trailing ?? (onPress && checked === undefined && !danger ? <Glyph icon={ChevronRight} size={18} color={palette.muted} /> : null)}
  </>;
  if (!onPress) return <View style={[styles.groupRow, disabled && styles.disabled]}>{content}</View>;
  return <Pressable accessibilityRole={checked === undefined ? 'button' : 'radio'} accessibilityLabel={label} disabled={disabled} onPress={onPress}
    accessibilityState={{ disabled: !!disabled, ...(checked === undefined ? {} : { checked }) }}
    style={({ pressed }) => [styles.groupRow, pressed && styles.raisedCard, disabled && styles.disabled]}>{content}</Pressable>;
}

/** A choice between a few short words. */
export function Segmented<T extends string>({ label, options, value, onChange, disabled }: {
  label?: string; options: readonly (readonly [T, string])[]; value: T; onChange: (value: T) => void; disabled?: boolean;
}) {
  const styles = useStyles();
  return <View accessibilityRole="radiogroup" accessibilityLabel={label} style={[styles.segment, disabled && styles.disabled]}>
    {options.map(([id, name]) => <Pressable key={id} accessibilityRole="radio" accessibilityState={{ checked: id === value, disabled: !!disabled }}
      disabled={disabled} style={[styles.segmentItem, id === value && styles.segmentOn]} onPress={() => onChange(id)}>
      <Text numberOfLines={1} style={[styles.segmentText, id === value && styles.segmentTextOn]}>{name}</Text>
    </Pressable>)}
  </View>;
}

/** Short words on a tint: a state, or what sets one item apart. */
export function Badge({ label, tone = 'plain' }: { label: string; tone?: 'plain' | 'accent' | 'danger' | 'success' }) {
  const styles = useStyles();
  const p = useTheme();
  const [color, backgroundColor] = {
    plain: [p.soft, p.fill], accent: [p.accent, p.accentSoft], danger: [p.danger, p.dangerSoft], success: [p.success, p.success + '22'],
  }[tone];
  return <Text style={[styles.badge, { color, backgroundColor }]}>{label}</Text>;
}

/** What a workspace shows before there is anything in it. */
export function EmptyState({ icon, title, children, onPress }: { icon?: LucideIcon; title: string; children?: ReactNode; onPress?: () => void }) {
  const styles = useStyles();
  const palette = useTheme();
  const compact = useKeyboardRaised();
  return <ScrollView style={styles.flex} contentContainerStyle={{ flexGrow: 1 }} keyboardShouldPersistTaps="handled"
    keyboardDismissMode={dragDismiss}>
    <Pressable accessible={false} style={[styles.empty, compact && { paddingVertical: 6, paddingHorizontal: 16, gap: 6 }]}
      onPress={onPress ?? Keyboard.dismiss}>
      {!compact && (icon ? <View style={{ width: 60, height: 60, borderRadius: 30, alignItems: 'center', justifyContent: 'center', backgroundColor: palette.accentSoft, marginBottom: 6 }}>
        <Glyph icon={icon} size={27} color={palette.accent} /></View>
        : <Image accessible={false} source={require('../../../assets/brazier-icon.png')} style={{ width: 60, height: 60, borderRadius: 16, marginBottom: 6 }} />)}
      <Text accessibilityRole="header" style={[styles.brand, { fontSize: compact ? 19 : 24, textAlign: 'center' }]}>{title}</Text>
      {children}
    </Pressable>
  </ScrollView>;
}

/** The field a message is written in, with its tools on a row of their own so the words get the full width. */
export function Composer({ input, tools, actions, onToolsWidth }: {
  input: ReactNode; tools?: ReactNode; actions: ReactNode; onToolsWidth?: (width: number) => void;
}) {
  const styles = useStyles();
  return <View style={styles.composer}>
    {input}
    <View style={styles.composerBar}>
      {onToolsWidth ? <View style={[styles.flex, { flexDirection: 'row', alignItems: 'center', gap: 4, flexWrap: 'wrap' }]}
        onLayout={event => onToolsWidth(event.nativeEvent.layout.width)}>{tools}</View>
        : <ScrollView horizontal showsHorizontalScrollIndicator={false} keyboardShouldPersistTaps="handled" style={styles.flex}
          contentContainerStyle={{ alignItems: 'center', gap: 6 }}>{tools}</ScrollView>}
      {actions}
    </View>
  </View>;
}

export function SendButton({ label, onPress, disabled }: { label: string; onPress: () => void; disabled?: boolean }) {
  const styles = useStyles();
  const palette = useTheme();
  return <Pressable accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ disabled: !!disabled }} hitSlop={6} disabled={disabled}
    style={({ pressed }) => [styles.send, disabled && styles.sendOff, pressed && { opacity: 0.7 }]} onPress={onPress}>
    <ArrowUp size={21} strokeWidth={2.4} color={disabled ? palette.muted : palette.onAccent} />
  </Pressable>;
}

export function StopButton({ label = 'Stop', onPress }: { label?: string; onPress: () => void }) {
  const styles = useStyles();
  const palette = useTheme();
  return <Pressable accessibilityRole="button" accessibilityLabel={label} hitSlop={6} onPress={onPress}
    style={({ pressed }) => [styles.send, { backgroundColor: palette.text }, pressed && { opacity: 0.7 }]}>
    <Square size={13} color={palette.bg} fill={palette.bg} />
  </Pressable>;
}

/** Follow the bottom after native layout settles. The keyboard and composer
 * can resize the viewport without any change to the transcript content. */
export function useTranscriptScroll() {
  const ref = useRef<ScrollView>(null);
  const follower = useMemo(createBottomFollower, []);
  const [atBottom, setAtBottom] = useState(true);
  const followBottom = () => { follower.follow(); setAtBottom(true); };
  const props = useMemo(() => {
    let pending = false;
    let viewport = 0;
    function align() {
      if (pending || !follower.following()) return;
      pending = true;
      requestAnimationFrame(() => {
        pending = false;
        if (follower.following()) ref.current?.scrollToEnd({ animated: false });
      });
    }
    const onScroll: ScrollViewProps['onScroll'] = ({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) => {
      follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height });
      setAtBottom(follower.following());
    };
    const onLayout: ScrollViewProps['onLayout'] = event => {
      viewport = event.nativeEvent.layout.height;
      align();
    };
    const onContentSizeChange = (_width: number, height: number) => {
      if (follower.resized(height, viewport)) align();
      setAtBottom(follower.following());
    };
    return { ref, onLayout, onContentSizeChange, scrollEventThrottle: 64, onScroll };
  }, [follower]);
  const jump = () => {
    followBottom();
    ref.current?.scrollToEnd({ animated: true });
  };
  return { atBottom, follower, props, followBottom, jump };
}

const KeepReadingPosition = createContext<(() => void) | undefined>(undefined);

export function Transcript({ scroll, ...rest }: ScrollViewProps & { scroll: ReturnType<typeof useTranscriptScroll> }) {
  return <KeepReadingPosition.Provider value={scroll.follower.keepPosition}>
    <ScrollView {...rest} {...scroll.props} />
  </KeepReadingPosition.Provider>;
}

/** Opening details changes the content height without adding a new reply. */
export function useTranscriptDetails() {
  const keepPosition = useContext(KeepReadingPosition);
  const [open, setOpen] = useState(false);
  return [open, () => { keepPosition?.(); setOpen(value => !value); }] as const;
}

/** Floats over a transcript that has been scrolled away from its newest message. */
export function JumpToLatest({ onPress }: { onPress: () => void }) {
  const palette = useTheme();
  return <View pointerEvents="box-none" style={{ position: 'absolute', left: 0, right: 0, bottom: 10, alignItems: 'center' }}>
    <Pressable accessibilityRole="button" accessibilityLabel="Go to bottom" hitSlop={8} onPress={onPress} style={({ pressed }) => ({
      width: 38, height: 38, borderRadius: 19, alignItems: 'center', justifyContent: 'center', backgroundColor: pressed ? palette.thumb : palette.fill,
      borderWidth: StyleSheet.hairlineWidth, borderColor: palette.dark ? palette.thumb : palette.line,
      shadowColor: '#000', shadowOpacity: palette.dark ? 0.5 : 0.15, shadowRadius: 8, shadowOffset: { width: 0, height: 3 }, elevation: 4,
    })}>
      <Glyph icon={ArrowDown} size={18} color={palette.text} />
    </Pressable>
  </View>;
}
