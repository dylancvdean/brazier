import { KeyboardOff, Settings2, SquarePen, X, type LucideIcon } from 'lucide-react-native';
import type { ReactNode } from 'react';
import { Keyboard, Pressable, ScrollView, Text, useWindowDimensions, View } from 'react-native';
import { useTheme } from './theme.ts';
import { Drawer, Glyph, IconButton, TextInput, useKeyboardRaised, useStyles } from './ui.tsx';

/** A workspace in the menu: Chat, Agent, Generate and so on. */
export type Mode = { id: string; label: string; icon: LucideIcon; count?: number; disabled?: boolean; onPress: () => void };

/** What every workspace's menu shares: where inference runs, the workspaces, and the way to Settings. */
export type Navigation = {
  /** The current host and user for completion notification destinations. */
  account: string;
  modes: readonly Mode[];
  /** `busy` while a reply is being written, which moving to another machine would discard. */
  host: (busy: boolean, pill?: boolean) => ReactNode;
  onSettings: () => void;
};

function ModeRow({ mode, current, onPress }: { mode: Mode; current: boolean; onPress: () => void }) {
  const styles = useStyles();
  const palette = useTheme();
  const { label, icon, count = 0, disabled } = mode;
  return <Pressable accessibilityRole="button" accessibilityState={{ selected: current, disabled: !!disabled }} disabled={disabled} onPress={onPress}
    accessibilityLabel={count ? `${label}, ${count} unread` : label}
    style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', gap: 13, minHeight: 46, paddingHorizontal: 12, borderRadius: 13 },
      current ? styles.listItemOn : pressed && styles.raisedCard, disabled && styles.disabled]}>
    <Glyph icon={icon} size={20} color={current ? palette.accent : palette.soft} />
    <Text style={[styles.listText, { fontWeight: current ? '600' : '500' }]}>{label}</Text>
    {count > 0 ? <Text style={[styles.badge, { color: palette.onAccent, backgroundColor: palette.accent }]}>{count}</Text> : null}
  </Pressable>;
}

export function DrawerSearch({ label, query, onChange, onSubmit }: {
  label: string; query: string; onChange: (text: string) => void; onSubmit: () => void;
}) {
  const styles = useStyles();
  return <View style={[styles.inline, { paddingHorizontal: 12, paddingTop: 8, paddingBottom: 4 }]}>
    <TextInput accessibilityLabel={label} style={[styles.input, styles.flex, { minHeight: 40, paddingVertical: 8 }]}
      value={query} onChangeText={onChange} placeholder={label} autoCapitalize="none"
      autoCorrect={false} returnKeyType="search" onSubmitEditing={onSubmit} />
    {query ? <IconButton icon={X} size={17} label="Clear search" onPress={() => onChange('')} /> : null}
  </View>;
}

/**
 * The menu of a workspace: the machine at the top, the workspaces, then what this one keeps (`children`). It is laid
 * out the same everywhere, like the desktop's sidebar.
 */
export function WorkspaceDrawer({ open, onClose, navigation, extra = [], current, busy = false, title, newLabel, newDisabled, onNew, children }: {
  open: boolean; onClose: () => void; navigation: Navigation; extra?: readonly Mode[]; current: string; busy?: boolean;
  title?: string; newLabel?: string; newDisabled?: boolean; onNew?: () => void; children?: ReactNode;
}) {
  const styles = useStyles();
  const keyboardRaised = useKeyboardRaised();
  const searching = keyboardRaised && !!title && !!onNew;
  const compact = useWindowDimensions().height < 500;
  const go = (next: () => void) => { onClose(); next(); };
  const settings = <ModeRow mode={{ id: 'settings', label: 'Settings', icon: Settings2, onPress: navigation.onSettings }} current={false}
    onPress={() => go(navigation.onSettings)} />;
  return <Drawer open={open} label="menu" onClose={onClose}>
    {searching ? null : <ScrollView style={{ flexGrow: 0, flexShrink: 1, maxHeight: title ? '48%' : undefined }}
      contentContainerStyle={{ paddingHorizontal: 12, paddingTop: 6, gap: 10 }} keyboardShouldPersistTaps="handled">
      {navigation.host(busy)}
      <View style={{ gap: 2 }}>
        {[...navigation.modes, ...extra].map((mode) => <ModeRow key={mode.id} mode={mode} current={mode.id === current}
          onPress={() => mode.id === current ? onClose() : go(mode.onPress)} />)}
        {compact ? settings : null}
      </View>
    </ScrollView>}
    {title ? <View style={{ flexDirection: 'row', alignItems: 'center', paddingLeft: 20, paddingRight: 14, paddingTop: compact || searching ? 2 : 14 }}>
      <Text accessibilityRole="header" style={[styles.heading, styles.flex, { fontSize: 18 }]}>{title}</Text>
      {searching ? <IconButton icon={KeyboardOff} label="Hide keyboard" onPress={Keyboard.dismiss} /> : null}
      {onNew ? <IconButton filled icon={SquarePen} size={18} label={newLabel ?? 'New'} disabled={newDisabled} onPress={onNew} /> : null}
    </View> : null}
    <View style={styles.flex}>{children}</View>
    {compact || searching ? null : <View style={{ paddingHorizontal: 12, paddingVertical: 6 }}>{settings}</View>}
  </Drawer>;
}
