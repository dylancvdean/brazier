import { useEffect, useRef } from 'react'
import { scanWebcam } from '../../qrScanner'

export function PairingScanner({ onCode, onError, onCancel }: {
  onCode: (code: string) => void
  onError: (message: string) => void
  onCancel: () => void
}): React.JSX.Element {
  const video = useRef<HTMLVideoElement>(null)
  const callbacks = useRef({ onCode, onError })
  callbacks.current = { onCode, onError }
  useEffect(() => {
    if (!video.current) return
    return scanWebcam(video.current, (code) => callbacks.current.onCode(code),
      (message) => callbacks.current.onError(message))
  }, [])
  return <div className="settings-group">
    <p>Point your webcam at the host’s QR code. Review the invitation before pairing.</p>
    <video ref={video} autoPlay muted playsInline aria-label="Pairing webcam preview"
      style={{ width: '100%', maxWidth: 560, maxHeight: 320, borderRadius: 8 }} />
    <button type="button" className="secondary-action" onClick={onCancel}>Cancel scan</button>
  </div>
}
