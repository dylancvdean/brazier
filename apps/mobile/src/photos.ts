import * as DocumentPicker from 'expo-document-picker';
import { File } from 'expo-file-system';
import * as ImagePicker from 'expo-image-picker';
import { attachmentSizeError, attachmentType } from './attachments.ts';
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

/** A file chosen for a chat message, read only when it is sent to the host. */
export type PickedFile = { name: string; mimeType: string; read(): Promise<string> };

function fromDisk(uri: string, name: string, mimeType: string, size?: number | null): PickedFile {
  return {
    name, mimeType,
    async read() {
      const file = new File(uri);
      const problem = attachmentSizeError(name, size ?? file.size ?? 0);
      if (problem) throw new Error(problem);
      return file.base64();
    },
  };
}

/** Photos and videos from the library. As with `pickPhoto`, a photo kept as HEIC arrives as a JPEG. */
export async function pickLibraryMedia(): Promise<PickedFile[]> {
  const picked = await ImagePicker.launchImageLibraryAsync({
    mediaTypes: ['images', 'videos'], quality: 0.9, base64: true, allowsMultipleSelection: true, selectionLimit: 10,
    preferredAssetRepresentationMode: ImagePicker.UIImagePickerPreferredAssetRepresentationMode.Compatible,
  });
  if (picked.canceled) return [];
  return picked.assets.map((asset, index): PickedFile => {
    const video = asset.type === 'video' || !!asset.mimeType?.startsWith('video/');
    const mimeType = asset.mimeType ?? (video ? 'video/mp4' : 'image/jpeg');
    const name = asset.fileName ?? `${video ? 'video' : 'photo'}-${index + 1}.${video ? 'mp4' : 'jpg'}`;
    const { base64 } = asset;
    if (!base64) return fromDisk(asset.uri, name, mimeType, asset.fileSize);
    return {
      name, mimeType,
      async read() {
        const problem = attachmentSizeError(name, base64.length * 0.75);
        if (problem) throw new Error(problem);
        return base64;
      },
    };
  });
}

/** Files from the Files app, or whichever document providers the phone has. */
export async function pickFiles(): Promise<PickedFile[]> {
  const picked = await DocumentPicker.getDocumentAsync({ multiple: true, copyToCacheDirectory: true });
  if (picked.canceled) return [];
  return picked.assets.map((asset) => fromDisk(asset.uri, asset.name, attachmentType(asset.name, asset.mimeType), asset.size));
}
