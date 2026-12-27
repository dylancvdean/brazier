import { memo, useMemo } from 'react';
import { Linking, Platform, ScrollView, StyleSheet, Text, View } from 'react-native';
import { parseMarkdown, type Inline } from './markdown.ts';
import { useTheme } from './theme.ts';

const mono = Platform.select({ ios: 'Menlo', default: 'monospace' });

const plain = (nodes: Inline[]): string => nodes.map((node) => 'children' in node ? plain(node.children) : node.text).join('');

/** One width per column, from its longest cell, so that rows line up although each lays itself out. */
const columnWidths = (rows: Inline[][][]): number[] => rows[0].map((_cell, col) =>
  Math.min(240, Math.max(72, 28 + 8 * Math.max(...rows.map((row) => plain(row[col] ?? []).length)))));

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const p = useTheme();
  const blocks = useMemo(() => parseMarkdown(text), [text]);
  const styles = useMemo(() => StyleSheet.create({
    body: { fontSize: 16, lineHeight: 24, color: p.text },
    code: { fontFamily: mono, fontSize: 14, color: p.text, backgroundColor: p.fill },
    link: { color: p.accent, textDecorationLine: 'underline' },
    pre: { borderRadius: 14, backgroundColor: p.card, overflow: 'hidden' },
    language: { fontSize: 12, fontWeight: '600', color: p.muted, paddingHorizontal: 13, paddingTop: 10 },
    preText: { fontFamily: mono, fontSize: 13, lineHeight: 19, color: p.soft, padding: 13 },
    quote: { borderLeftWidth: 3, borderColor: p.line, paddingLeft: 11 },
    rule: { height: StyleSheet.hairlineWidth, backgroundColor: p.line, marginVertical: 4 },
    item: { flexDirection: 'row', gap: 8 },
    marker: { fontSize: 16, lineHeight: 24, color: p.muted, minWidth: 14 },
    tableWrap: { borderRadius: 14, backgroundColor: p.card, overflow: 'hidden' },
    tableRow: { flexDirection: 'row', borderBottomWidth: StyleSheet.hairlineWidth, borderBottomColor: p.line },
    tableHeaderRow: { backgroundColor: p.fill },
    tableCell: { flexGrow: 1, flexShrink: 0, paddingHorizontal: 12, paddingVertical: 8, borderRightWidth: StyleSheet.hairlineWidth, borderRightColor: p.line },
    tableCellText: { fontSize: 14, lineHeight: 20, color: p.text },
  }), [p]);

  const inline = (nodes: Inline[], prefix: string) => nodes.map((node, index) => {
    const key = `${prefix}.${index}`;
    if (node.type === 'text') return node.text;
    if (node.type === 'code') return <Text key={key} style={styles.code}>{node.text}</Text>;
    if (node.type === 'link') {
      return <Text key={key} style={styles.link} accessibilityRole="link"
        onPress={() => { void Linking.openURL(node.href).catch(() => undefined); }}>{inline(node.children, key)}</Text>;
    }
    return <Text key={key} style={node.type === 'strong' ? { fontWeight: '700' } : { fontStyle: 'italic' }}>
      {inline(node.children, key)}
    </Text>;
  });

  return <View style={{ gap: 11 }}>
    {blocks.map((block, index) => {
      const key = String(index);
      if (block.type === 'rule') return <View key={key} style={styles.rule} />;
      if (block.type === 'code') {
        return <View key={key} style={styles.pre}>
          {block.language ? <Text style={styles.language}>{block.language}</Text> : null}
          <ScrollView horizontal><Text selectable style={styles.preText}>{block.text}</Text></ScrollView>
        </View>;
      }
      if (block.type === 'table') {
        const widths = columnWidths([block.headers, ...block.rows]);
        return <ScrollView key={key} horizontal style={styles.tableWrap} contentContainerStyle={{ minWidth: '100%' }}>
          <View style={{ flexGrow: 1 }}>
            <View style={[styles.tableRow, styles.tableHeaderRow]}>
              {block.headers.map((cell, col) => (
                <View key={`${key}.h.${col}`} style={[styles.tableCell, { flexBasis: widths[col] }, col === block.headers.length - 1 && { borderRightWidth: 0 }]}>
                  <Text selectable style={[styles.tableCellText, { fontWeight: '700', textAlign: block.alignments[col] }]}>
                    {inline(cell, `${key}.h.${col}`)}
                  </Text>
                </View>
              ))}
            </View>
            {block.rows.map((row, rowIndex) => (
              <View key={`${key}.r.${rowIndex}`} style={[styles.tableRow, rowIndex === block.rows.length - 1 && { borderBottomWidth: 0 }]}>
                {row.map((cell, col) => (
                  <View key={`${key}.r.${rowIndex}.${col}`} style={[styles.tableCell, { flexBasis: widths[col] }, col === row.length - 1 && { borderRightWidth: 0 }]}>
                    <Text selectable style={[styles.tableCellText, { textAlign: block.alignments[col] }]}>
                      {inline(cell, `${key}.r.${rowIndex}.${col}`)}
                    </Text>
                  </View>
                ))}
              </View>
            ))}
          </View>
        </ScrollView>;
      }
      if (block.type === 'heading') {
        const size = [22, 20, 18, 17, 16, 16][block.level - 1];
        return <Text key={key} selectable accessibilityRole="header"
          style={[styles.body, { fontSize: size, lineHeight: size + 8, fontWeight: '700' }]}>
          {inline(block.children, key)}
        </Text>;
      }
      if (block.type === 'item') {
        return <View key={key} style={[styles.item, { marginLeft: block.depth * 16 }]}>
          <Text style={styles.marker}>{block.marker}</Text>
          <Text selectable style={[styles.body, { flex: 1 }]}>{inline(block.children, key)}</Text>
        </View>;
      }
      const body = <Text key={key} selectable style={[styles.body, block.type === 'quote' && { color: p.soft }]}>
        {inline(block.children, key)}
      </Text>;
      return block.type === 'quote' ? <View key={key} style={styles.quote}>{body}</View> : body;
    })}
  </View>;
});
