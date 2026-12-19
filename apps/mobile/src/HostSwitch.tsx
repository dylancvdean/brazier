import { ChevronDown } from 'lucide-react-native';
import { useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, Text, View } from 'react-native';
import { identityName, locationChoices } from './hosts.ts';
import type { SavedHosts } from './storage.ts';
import { SelectionMark, Glyph, Action, barTextScale, Sheet, useStyles } from './ui.tsx';

/**
 * Shows where inference runs and lets it be changed in place, the mobile form of the desktop's location
 * pill. Under a `title` it is the second line of a top bar; without one it is a pill of its own.
 */
export function HostSwitch({ saved, title, busy = false, onSelect, onManage }: {
  saved: SavedHosts; title?: string;
  /** A reply is being written; moving it mid-turn would discard it. */
  busy?: boolean;
  onSelect: (id: string) => void; onManage: () => void;
}) {
  const styles = useStyles();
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
  return <>
    {title === undefined
      ? <Pressable accessibilityRole="button" accessibilityLabel={hint} hitSlop={6} style={[styles.chip, { alignSelf: 'center' }]}
        onPress={() => setOpen(true)}>
        <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{current}</Text><Glyph icon={ChevronDown} size={14} />
      </Pressable>
      : <Pressable accessibilityRole="button" accessibilityLabel={`${title}. ${hint}`} hitSlop={4}
        style={{ flex: 1, minHeight: 44, justifyContent: 'center' }} onPress={() => setOpen(true)}>
        <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={[styles.topTitle, { flex: 0 }]}>{title}</Text>
        <View style={styles.inline}><Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={[styles.listMeta, { flexShrink: 1 }]}>{current}</Text><Glyph icon={ChevronDown} size={14} /></View>
      </Pressable>}
    <Sheet title="Inference runs on" visible={open} onClose={() => setOpen(false)} onDismiss={dismissed}>
      <ScrollView>
        {choices.map(({ id, name, detail, selected }) => <Pressable key={id} accessibilityRole="radio"
          accessibilityState={{ checked: selected, disabled: busy && !selected }} disabled={busy && !selected}
          style={[styles.listItem, selected && styles.listItemOn, busy && !selected && styles.disabled]}
          onPress={() => selected ? setOpen(false) : leave(() => onSelect(id))}>
          <SelectionMark selected={selected} />
          <View style={styles.flex}>
            <Text numberOfLines={1} style={styles.listText}>{name}</Text>
            <Text numberOfLines={1} style={styles.listMeta}>{detail}</Text>
          </View>
        </Pressable>)}
        {busy ? <Text style={[styles.listMeta, { paddingHorizontal: 18, paddingTop: 8 }]}>
          Stop the reply before moving it to another machine.</Text> : null}
        <View style={{ padding: 18 }}>
          <Action label="Add or manage hosts…" quiet onPress={() => leave(onManage)} />
        </View>
      </ScrollView>
    </Sheet>
  </>;
}
