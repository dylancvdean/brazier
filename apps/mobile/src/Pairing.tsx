import { CameraView, useCameraPermissions } from 'expo-camera';
import { fetch } from 'expo/fetch';
import * as Device from 'expo-device';
import { ChevronDown, ChevronRight, QrCode } from 'lucide-react-native';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { BackHandler, Keyboard, Platform, Pressable, ScrollView, Text, View } from 'react-native';
import type { TextInput as NativeTextInput } from 'react-native';
import { parsePairingInvite } from '../../../packages/pairing/src/invite.ts';
import {
  claimInvite, pairingOrigin, pairingRequest, previewInvite, UnreachableError,
  type Credential, type HostUser, type InviteInput, type Preview,
} from './api.ts';
import { checkLocalNetwork } from './localNetwork';
import { postPairing } from './tlsPinning';
import { pairingTarget } from './hosts.ts';
import { useTheme } from './theme.ts';
import { describeScopes } from './navigation.ts';
import { Action, Busy, dragDismiss, ErrorText, errorText, Glyph, Group, Header, TextInput, useStyles } from './ui.tsx';

const androidEmulator = __DEV__ && Platform.OS === 'android';
const emptyInvite = { origin: '', pairingId: '', code: '' };
const deviceName = Device.deviceName || Device.modelName || (Platform.OS === 'ios' ? 'iPhone' : 'Android device');

function inviteCertificate(invite: object): { certificateSha256?: string } {
  return 'certificateSha256' in invite && typeof invite.certificateSha256 === 'string'
    ? { certificateSha256: invite.certificateSha256 } : {};
}

const fields = [
  { field: 'origin', label: 'Host address', placeholder: 'https://192.168.1.20:7614' },
  { field: 'pairingId', label: 'Pairing ID', placeholder: 'From the invite' },
  { field: 'code', label: 'Pairing code', placeholder: 'From the invite' },
] as const;

/** `onPaired` must persist the credential and throw if it cannot. `header` and `footer` scroll with the form. */
export function Pairing({ onPaired, onCancel, header, footer, saved }: {
  saved: Record<string, Pick<Credential, 'origin' | 'certificateSha256'>>;
  onPaired: (credential: Credential, hostName: string, user?: HostUser) => Promise<void>; onCancel?: () => void;
  header?: ReactNode; footer?: ReactNode;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [permission, requestPermission] = useCameraPermissions();
  const [scanning, setScanning] = useState(false);
  const scanLock = useRef(false);
  const [inviteText, setInviteText] = useState('');
  const [input, setInput] = useState<InviteInput>(emptyInvite);
  const [review, setReview] = useState<{ input: InviteInput; preview: Preview } | null>(null);
  const [manual, setManual] = useState(false);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const form = useRef<ScrollView>(null);
  useEffect(() => {
    if (error) form.current?.scrollTo({ y: 0, animated: false });
  }, [error]);
  const inputs = useRef<Partial<Record<typeof fields[number]['field'], NativeTextInput | null>>>({});

  function cancelReview() {
    setReview(null); setInput(emptyInvite); setInviteText('');
  }

  // Back steps out of the review or the scanner before it leaves pairing.
  const nested = !!review || scanning;
  useEffect(() => {
    if (!nested) return undefined;
    const listener = BackHandler.addEventListener('hardwareBackPress', () => {
      if (busy) return true;
      if (review) cancelReview();
      else setScanning(false);
      return true;
    });
    return () => listener.remove();
  }, [nested, review, busy]);

  function parse(text: string) {
    // The iOS keyboard curls the quotes of an invite that is typed or dictated.
    const invite = parsePairingInvite(text) ?? parsePairingInvite(text.replace(/[“”]/g, '"'));
    if (!invite) throw new Error('This is not a supported Brazier invite. Use the host’s QR or Copy invite.');
    if (invite.version === 1 && invite.expiresAt <= Date.now() / 1000) {
      throw new Error('This invite expired. Ask the host for a fresh invite.');
    }
    return invite;
  }

  async function inspect(candidate: InviteInput) {
    Keyboard.dismiss();
    setBusy('Contacting the host…');
    setError('');
    try {
      const target = pairingTarget({ ...candidate, origin: pairingOrigin(candidate.origin, androidEmulator),
        pairingId: candidate.pairingId.trim(), code: candidate.code.trim() }, saved);
      if (!target.pairingId || !target.code) throw new Error('Enter the pairing ID and code.');
      // The check connects directly, so a host behind the phone's proxy can
      // fail it and still be reachable: only report it if the request fails too.
      const unreachable = await checkLocalNetwork(target.origin).then(() => null, (cause: unknown) => cause);
      const preview = await previewInvite(pairingRequest(fetch, target, postPairing), target).catch((cause: unknown) => {
        throw unreachable && cause instanceof UnreachableError ? unreachable : cause;
      });
      setReview({ input: target, preview });
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy('');
    }
  }

  async function scan() {
    setError('');
    if (!permission?.granted && !(await requestPermission()).granted) {
      setError('Camera access is off. You can still paste an invite below.');
      return;
    }
    scanLock.current = false;
    setScanning(true);
  }

  async function claim() {
    if (!review) return;
    setBusy('Pairing…');
    setError('');
    try {
      const target = pairingTarget(review.input, saved);
      const issued = await claimInvite(pairingRequest(fetch, target, postPairing), target, review.preview, deviceName);
      try {
        await onPaired(issued, review.preview.daemon.display_name, review.preview.user);
      } catch {
        throw new Error('Invite claimed, but the credential was not saved. Ask the host to revoke this device and issue a fresh invite.');
      }
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy('');
      setReview(null);
      setInviteText('');
      setInput(emptyInvite);
    }
  }

  // An older invite without an address needs one typed in.
  const showFields = manual || (!input.origin && !!input.pairingId);
  const title = !review ? 'Pair with your host'
    : review.preview.user ? `Joining ${review.preview.daemon.display_name} as ${review.preview.user.name}` : 'Review pairing';
  const back = busy ? undefined : review ? cancelReview : scanning ? () => setScanning(false) : onCancel;

  return <>{back || onCancel ? <Header title="" onBack={back ?? (() => undefined)} /> : null}
  <ScrollView ref={form} key={review ? 'review' : scanning ? 'scanner' : 'invite'} contentContainerStyle={[styles.panel, { paddingBottom: 40 }]} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
    {review || scanning ? null : header}
    <Text accessibilityRole="header" style={header && !review && !scanning ? styles.heading : styles.brand}>{title}</Text>
    {error ? <ErrorText message={error} /> : null}
    {review ? <>
      <Text style={styles.body}>{review.preview.user?.role === 'member'
        ? `This phone will see ${review.preview.user.name}’s conversations, files and memories on this host, and nobody else’s. Check that these match what the host shows, then confirm.`
        : 'Check that these match what the host shows, then confirm.'}</Text>
      <Group>
        {([
          ['Host', review.preview.daemon.display_name], ['Address', review.input.origin],
          ['This device', review.preview.pairing.client_name || deviceName], ['Access', describeScopes(review.preview.pairing.scopes)],
        ] as const).map(([label, value]) => <View key={label} accessible style={[styles.groupRow, { alignItems: 'flex-start', paddingVertical: 13 }]}>
          <Text style={[styles.listMeta, { width: 88, fontSize: 15, lineHeight: 22 }]}>{label}</Text>
          <Text style={[styles.body, styles.flex, { fontSize: 15, lineHeight: 22 }]}>{value}</Text>
        </View>)}
      </Group>
      {review.preview.warnings?.map(({ code, message }) => <View key={code + message} accessible accessibilityRole="alert"
        style={[styles.card, { borderColor: palette.danger }]}>
        <Text style={styles.label}>{code === 'agent_host_access' ? 'Agent access' : 'Before you confirm'}</Text>
        <Text style={styles.body}>{message}</Text>
      </View>)}
      {busy ? <Busy label={busy} /> : null}
      <Action label="Confirm and pair" disabled={!!busy} onPress={() => void claim()} />
      <Action label="Cancel" disabled={!!busy} quiet onPress={cancelReview} />
    </> : scanning ? <>
      <Text style={styles.body}>Point the camera at the QR code shown on the host.</Text>
      <CameraView barcodeScannerSettings={{ barcodeTypes: ['qr'] }} style={styles.camera}
        onBarcodeScanned={({ data }) => {
          if (scanLock.current) return;
          scanLock.current = true;
          setScanning(false);
          try {
            const invite = parse(data);
            const candidate = { origin: invite.origin ?? '', pairingId: invite.pairingId, code: invite.code,
              ...inviteCertificate(invite) };
            setInput(candidate);
            if (candidate.origin) void inspect(candidate);
          } catch (cause) {
            setError(errorText(cause));
          }
        }} />
      <Text style={[styles.listMeta, { textAlign: 'center' }]}>Manage → Connections → Invite Devices</Text>
    </> : <>
      <Text style={[styles.body, { color: palette.soft }]}>On your host, open Manage → Connections → Invite Devices. Create an invitation and scan its QR code or paste it here.</Text>
      <Action icon={QrCode} label="Scan QR code" quiet={!!inviteText.trim()} disabled={!!busy} onPress={() => void scan()} />
      <TextInput accessibilityLabel="Pairing invite" placeholder="Paste pairing invite" value={inviteText}
        style={[styles.input, styles.invite]} editable={!busy} onChangeText={setInviteText} multiline
        keyboardType={Platform.OS === 'android' ? 'visible-password' : 'default'}
        autoCapitalize="none" autoCorrect={false} spellCheck={false} autoComplete="off" />
      <Action label="Review invite" quiet={!inviteText.trim()} disabled={!!busy || !inviteText.trim()} onPress={() => {
        Keyboard.dismiss();
        try {
          const invite = parse(inviteText);
          const candidate = { origin: invite.origin ?? input.origin, pairingId: invite.pairingId, code: invite.code,
            ...inviteCertificate(invite) };
          setInput(candidate);
          if (candidate.origin) void inspect(candidate);
          else setError('Enter the host address below to review this invite.');
        } catch (cause) {
          setError(errorText(cause));
        }
      }} />
      <Pressable accessibilityRole="button" accessibilityState={{ expanded: showFields }} hitSlop={8} style={[styles.inline, { paddingVertical: 8, paddingHorizontal: 4 }]}
        onPress={() => setManual(!manual)}>
        <Text style={[styles.label, { fontSize: 14 }]}>Enter the invite details instead</Text>
        <Glyph icon={showFields ? ChevronDown : ChevronRight} size={16} color={palette.muted} />
      </Pressable>
      {showFields ? <>{fields.map(({ field, label, placeholder }, index) => {
        const next = fields[index + 1]?.field;
        const complete = !!input.origin && !!input.pairingId && !!input.code;
        return <View key={field} style={styles.field}>
          <Text style={styles.label}>{label}</Text>
          <TextInput ref={(node) => { inputs.current[field] = node; }}
            accessibilityLabel={label} placeholder={placeholder} style={styles.input}
            editable={!busy} value={input[field]} onChangeText={(value) => setInput({ ...input, [field]: value })}
            autoCapitalize="none" autoCorrect={false} secureTextEntry={field === 'code'}
            keyboardType={field === 'origin' ? 'url' : 'default'}
            returnKeyType={next ? 'next' : 'done'} submitBehavior={next ? 'submit' : 'blurAndSubmit'}
            onSubmitEditing={() => {
              if (next) inputs.current[next]?.focus();
              else if (complete && !busy) void inspect(input);
            }} />
        </View>;
      })}
      <Action label="Review details" disabled={!!busy || !input.origin || !input.pairingId || !input.code}
        quiet onPress={() => void inspect(input)} /></> : null}
      {busy ? <Busy label={busy} /> : null}
    </>}
    {!review && !scanning ? footer : null}
  </ScrollView></>;
}
