// Native bridges deliver arbitrary mono PCM16LE buffers. Reframe them into
// the 80 ms packets the duplex backend consumes, or one WAV for dictation.
const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
export function encode(bytes: Uint8Array) {
  const chunks: string[] = [];
  let part = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const v = (bytes[i] << 16) | (bytes[i + 1] << 8) | (bytes[i + 2] || 0);
    part += alphabet[v >> 18] + alphabet[(v >> 12) & 63] +
      (i + 1 < bytes.length ? alphabet[(v >> 6) & 63] : '=') + (i + 2 < bytes.length ? alphabet[v & 63] : '=');
    if (part.length >= 4096) { chunks.push(part); part = ''; }
  }
  return chunks.join('') + part;
}

export function decode(text: string) {
  const bytes = new Uint8Array(Math.floor(text.replace(/=+$/, '').length * 3 / 4));
  let at = 0;
  for (let i = 0; i < text.length; i += 4) {
    const v = (alphabet.indexOf(text[i]) << 18) | (alphabet.indexOf(text[i + 1]) << 12) |
      (Math.max(0, alphabet.indexOf(text[i + 2])) << 6) | Math.max(0, alphabet.indexOf(text[i + 3]));
    bytes[at++] = v >> 16;
    bytes[at++] = v >> 8;
    bytes[at++] = v;
  }
  return bytes;
}

export function wav(frames: Uint8Array[]) {
  const length = frames.reduce((n, frame) => n + frame.length, 0);
  if (!length) throw Error('No audio captured. Try again.');
  const bytes = new Uint8Array(44 + length);
  const view = new DataView(bytes.buffer);
  bytes.set([82,73,70,70,0,0,0,0,87,65,86,69,102,109,116,32,16,0,0,0,1,0,1,0]);
  view.setUint32(4, length + 36, true);
  view.setUint32(24, 16000, true);
  view.setUint32(28, 32000, true);
  bytes.set([2,0,16,0,100,97,116,97], 32);
  view.setUint32(40, length, true);
  let offset = 44;
  for (const frame of frames) { bytes.set(frame, offset); offset += frame.length; }
  return encode(bytes);
}

export function packetizer(send: (audio: string, level: number) => void) {
  const packet = new Uint8Array(2560);
  let at = 0;
  return (data: Uint8Array) => {
    for (const byte of data) {
      packet[at++] = byte;
      if (at !== packet.length) continue;
      const samples = new Int16Array(packet.buffer);
      const power = samples.reduce((sum, sample) => sum + sample * sample, 0);
      send(encode(packet), Math.sqrt(power / samples.length) / 32768);
      at = 0;
    }
  };
}
