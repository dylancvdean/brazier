import * as ImagePicker from 'expo-image-picker';
import type { Photo } from './media.ts';

/** One photo from the library, in a format a host reads (iOS hands over a JPEG for what it stores as HEIC). Null if none was chosen. */
export async function pickPhoto(): Promise<(Photo & { uri: string }) | null> {
  const picked = await ImagePicker.launchImageLibraryAsync({
    mediaTypes: ['images'], quality: 0.9, base64: true,
    preferredAssetRepresentationMode: ImagePicker.UIImagePickerPreferredAssetRepresentationMode.Compatible,
  });
  const asset = picked.canceled ? undefined : picked.assets[0];
  if (!asset?.base64) return null;
  return { uri: asset.uri, base64: asset.base64, mimeType: asset.mimeType ?? 'image/jpeg', name: asset.fileName ?? undefined };
}
