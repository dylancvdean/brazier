import { ChevronsUpDown, Monitor, Settings2, Smartphone } from 'lucide-react-native';
import { useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { DEVICE_ID, identityName, locationChoices } from './hosts.ts';
import type { SavedHosts } from './storage.ts';
import { useTheme } from './theme.ts';
import { barTextScale, Glyph, Group, Row, Sheet, useStyles } from './ui.tsx';

/**
 * Shows where inference runs and lets it be changed in place, the mobile form of the desktop's location
 * pill. `wide` is the row at the top of a workspace's menu; otherwise it is a pill of its own.
 */
export function HostSwitch({ saved, wide = false, status, online, busy = false, onSelect, onManage }: {
  saved: SavedHosts; wide?: boolean;
  /** In the wide form, a line on the state of the connection, and whether that state is good. */
  status?: string; online?: boolean;
  /** A reply is being written; moving it mid-turn would discard it. */
  busy?: boolean;
  onSelect: (id: string) => void; onManage: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [open, setOpen] = useState(false);
  // On iOS a modal whose screen is hidden while it is still closing never finishes, and no modal opens after it.
  const afterDismiss = useRef<(() => void) | null>(null);
  const leave = (next: () => void) => {
    setOpen(false);
    if (Platform.OS === 'ios') afterDismiss.current = next; else next();
  };
  const dismissed = () => { const next = afterDismiss.current; afterDismiss.current = null; next?.(); };
  const choices = locationChoices(saved.index, saved.credentials);
  const place = choices.find(({ selected }) => selected)?.name ?? 'Choose';
  // On a host with other users, the name this phone is known by there.
  const as = identityName(saved.index.hosts.find(({ id }) => id === saved.index.active)?.user);
  const current = as ? `${place}  ·  ${as}` : place;
  const hint = `Inference runs on ${place}${as ? `, as ${as}` : ''}. Change`;
  const icon = saved.index.active === DEVICE_ID ? Smartphone : Monitor;
  return <>
    {!wide
      ? <Pressable accessibilityRole="button" accessibilityLabel={hint} hitSlop={6} style={[styles.chip, { alignSelf: 'center', maxWidth: 280 }]}
        onPress={() => setOpen(true)}>
        <Glyph icon={icon} size={15} />
        <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{current}</Text>
        <Glyph icon={ChevronsUpDown} size={14} color={palette.muted} />
      </Pressable>
      : <Pressable accessibilityRole="button" accessibilityLabel={hint} onPress={() => setOpen(true)}
        style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', gap: 12, padding: 11, borderRadius: 16, backgroundColor: palette.card },
          pressed && styles.raisedCard]}>
        <View style={{ width: 38, height: 38, borderRadius: 11, alignItems: 'center', justifyContent: 'center', backgroundColor: palette.fill }}>
          <Glyph icon={icon} size={20} />
        </View>
        <View style={styles.flex}>
          <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={[styles.listText, { flex: 0, fontWeight: '600' }]}>{current}</Text>
          {status ? <View style={styles.inline}>
            <View style={{ width: 7, height: 7, borderRadius: 4, backgroundColor: online ? palette.success : palette.danger }} />
            <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={[styles.listMeta, { flexShrink: 1 }]}>{status}</Text>
          </View> : null}
        </View>
        <Glyph icon={ChevronsUpDown} size={17} color={palette.muted} />
      </Pressable>}
    <Sheet title="Where models run" visible={open} onClose={() => setOpen(false)} onDismiss={dismissed}>
      <ScrollView contentContainerStyle={{ paddingHorizontal: 16, gap: 14 }}>
        <Group footer={busy ? 'Stop the reply before moving it to another machine.' : undefined}>
          {choices.map(({ id, name, detail, selected }) => <Row key={id} icon={id === DEVICE_ID ? Smartphone : Monitor} title={name} detail={detail}
            checked={selected} disabled={busy && !selected} onPress={() => selected ? setOpen(false) : leave(() => onSelect(id))} />)}
        </Group>
        <Group><Row icon={Settings2} title="Add or manage hosts" onPress={() => leave(onManage)} /></Group>
      </ScrollView>
    </Sheet>
  </>;
}
