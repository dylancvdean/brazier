import { ChevronLeft, ExternalLink } from 'lucide-react-native';
import { useState } from 'react';
import { FlatList, Linking, Pressable, Text, View } from 'react-native';
import { barTextScale, Glyph, IconButton, useStyles } from './ui.tsx';

type Component = { name: string; version: string; license: string; source: string };
/** Components that share one licence text. Written by `scripts/third-party-licenses.mjs` before the app is bundled. */
type Notice = { components: Component[]; text: string };

const title = ({ components }: Notice) => components.length === 1 ? components[0].name
  : `${components[0].name} and ${components.length - 1} more`;

/** The licences of the open-source software built into the app, as their terms require of a distributed binary. */
export function Licenses({ onClose }: { onClose: () => void }) {
  const styles = useStyles();
  // Read on first open: the texts are large and most sessions never show them.
  const [notices] = useState(() => require('./licenses.generated.json') as Notice[]);
  const [open, setOpen] = useState<number | null>(null);
  return <View style={styles.container}>
    <View style={styles.topBar}>
      <IconButton icon={ChevronLeft} label="Back" onPress={onClose} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>Licences</Text>
    </View>
    <FlatList data={notices} keyExtractor={(_, index) => String(index)} contentContainerStyle={styles.panel} initialNumToRender={20}
      extraData={open}
      ListHeaderComponent={<Text style={styles.listMeta}>Brazier is MIT licensed and is built with the open-source software
        listed here. Models you download carry their own licences, shown before each download.</Text>}
      renderItem={({ item, index }) => <View style={styles.card}>
        <Pressable accessibilityRole="button" accessibilityState={{ expanded: open === index }}
          onPress={() => setOpen(open === index ? null : index)} style={{ gap: 4 }}>
          <Text style={styles.body}>{title(item)}</Text>
          <Text style={styles.listMeta}>{[...new Set(item.components.map(({ license }) => license))].join(', ')}</Text>
        </Pressable>
        {open === index ? <>
          {item.components.map(({ name, version, source }) => <Pressable key={`${name}@${version}`} style={styles.inline} disabled={!source}
            accessibilityRole={source ? 'link' : undefined} onPress={source ? () => void Linking.openURL(source) : undefined}>
            <Text style={[styles.listMeta, { flexShrink: 1 }]}>{name}{version ? ` ${version}` : ''}</Text>
            {source ? <Glyph icon={ExternalLink} size={13} /> : null}
          </Pressable>)}
          <Text selectable style={styles.listMeta}>{item.text}</Text>
        </> : null}
      </View>} />
  </View>;
}
