import type { ReactNode } from 'react';
import { Switch, Text, View, type SwitchProps } from 'react-native';
import { useTheme } from './theme.ts';
import { useStyles } from './ui.tsx';

export function SettingsSection({ children }: { children: ReactNode }) {
  return <Text accessibilityRole="header" style={useStyles().section}>{children}</Text>;
}

export function SettingsCard({ children, selected = false, raised = false }: { children: ReactNode; selected?: boolean; raised?: boolean }) {
  const styles = useStyles();
  return <View style={[styles.card, raised && styles.raisedCard, selected && styles.selectedCard]}>{children}</View>;
}

export function SettingDescription({ title, children }: { title: ReactNode; children: ReactNode }) {
  const styles = useStyles();
  return <>
    <Text style={[styles.body, styles.settingsTitle]}>{title}</Text>
    {children ? <Text style={styles.listMeta}>{children}</Text> : null}
  </>;
}

export function SettingSwitch(props: SwitchProps) {
  const palette = useTheme();
  const off = palette.dark ? palette.thumb : '#c9c9cf';
  return <Switch
    trackColor={{ false: off, true: palette.accent }}
    thumbColor="#ffffff"
    // The track does not quite cover this, so while the switch is on it would show as a rim.
    ios_backgroundColor={props.value ? palette.accent : off}
    // iOS switches otherwise pin themselves to the top of their row.
    style={{ alignSelf: 'center' }}
    {...props}
  />;
}
