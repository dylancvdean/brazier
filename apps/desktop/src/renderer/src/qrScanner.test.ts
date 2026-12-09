import { createRequire } from 'node:module'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { encodePairingInvite, parsePairingInvite } from '../../../../../packages/pairing/src/invite'
import { scanWebcam } from './qrScanner'

const require = createRequire(import.meta.url)
// Generate the same QR matrix as the existing invitation display.
const QRCode = createRequire(require.resolve('react-qr-code'))('qr.js/lib/QRCode')

function pixels(text: string): ImageData {
  const code = new QRCode(-1, 1)
  code.addData(text)
  code.make()
  const size = (code.modules.length + 8) * 4
  const data = new Uint8ClampedArray(size * size * 4).fill(255)
  for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
    if (!code.modules[Math.floor(y / 4) - 4]?.[Math.floor(x / 4) - 4]) continue
    const offset = (y * size + x) * 4
    data[offset] = data[offset + 1] = data[offset + 2] = 0
  }
  return { data, width: size, height: size } as ImageData
}

function camera(image = pixels('not an invitation')) {
  const track = { stop: vi.fn(), addEventListener: vi.fn() }
  const stream = { getTracks: () => [track], getVideoTracks: () => [track] } as unknown as MediaStream
  const getUserMedia = vi.fn().mockResolvedValue(stream)
  vi.stubGlobal('navigator', { mediaDevices: { getUserMedia } })
  vi.stubGlobal('document', { createElement: () => ({
    getContext: () => ({ drawImage: vi.fn(), getImageData: () => image })
  }) })
  const video = { pause: vi.fn(), play: vi.fn().mockResolvedValue(undefined), srcObject: null,
    readyState: 2, videoWidth: image.width, videoHeight: image.height } as unknown as HTMLVideoElement
  return { video, getUserMedia, stream, track }
}

afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks() })

describe('pairing webcam scanner', () => {
  it('decodes the real invitation QR, preserving its pin, and releases the camera before review', async () => {
    const text = encodePairingInvite({ version: 1, origin: 'https://100.80.2.3:7614', pairingId: 'invite',
      code: 'secret', hostName: 'Studio', scopes: ['inference'], expiresAt: 2_000_000_000, certificateSha256: 'a'.repeat(64) })
    const { video, track, getUserMedia } = camera(pixels(text))
    const onCode = vi.fn((code: string) => {
      expect(track.stop).toHaveBeenCalledOnce()
      expect(parsePairingInvite(code)).toMatchObject({ certificateSha256: 'a'.repeat(64) })
    })
    const onError = vi.fn()
    const stop = scanWebcam(video, onCode, onError)
    await vi.waitFor(() => expect(onCode).toHaveBeenCalledWith(text))
    expect(getUserMedia.mock.calls[0][0].audio).toBe(false)
    expect(onCode).toHaveBeenCalledOnce()
    expect(onError).not.toHaveBeenCalled()
    expect(video.srcObject).toBeNull()
    stop()
  })

  it('releases a stream granted after the scanner was dismissed', async () => {
    const { video, track, stream, getUserMedia } = camera()
    let grant!: (stream: MediaStream) => void
    getUserMedia.mockImplementation(() => new Promise((resolve) => { grant = resolve }))
    const onCode = vi.fn(), onError = vi.fn()
    const stop = scanWebcam(video, onCode, onError)
    stop()
    grant(stream)
    await vi.waitFor(() => expect(track.stop).toHaveBeenCalledOnce())
    expect(video.play).not.toHaveBeenCalled()
    expect(video.srcObject).toBeNull()
    expect(onCode).not.toHaveBeenCalled()
    expect(onError).not.toHaveBeenCalled()
  })

  it('explains denied permission and leaves paste pairing available', async () => {
    const { video, getUserMedia } = camera()
    getUserMedia.mockRejectedValue(new DOMException('Denied', 'NotAllowedError'))
    const onError = vi.fn()
    scanWebcam(video, vi.fn(), onError)
    await vi.waitFor(() => expect(onError).toHaveBeenCalledWith(expect.stringContaining('paste the invitation')))
  })
})
