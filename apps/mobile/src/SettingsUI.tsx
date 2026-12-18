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
  return <Switch
    trackColor={{ false: palette.muted, true: palette.accent }}
    thumbColor={props.value ? palette.onAccent : palette.bg}
    ios_backgroundColor={palette.muted}
    {...props}
  />;
}
