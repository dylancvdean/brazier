import jsQR from 'jsqr'

export function cameraError(cause: unknown): string {
  const name = cause instanceof Error ? cause.name : ''
  if (name === 'NotAllowedError' || name === 'SecurityError') {
    return 'Camera access is off. Allow Brazier to use your camera in system settings, or paste the invitation.'
  }
  if (name === 'NotFoundError') return 'No webcam was found. Connect a camera or paste the invitation.'
  if (name === 'NotReadableError') return 'The webcam could not be opened. Close other apps using it or paste the invitation.'
  return 'Could not scan with the webcam. Try again or paste the invitation.'
}

/** Stop is synchronous, including while the camera permission prompt is pending. */
export function scanWebcam(
  video: HTMLVideoElement,
  onCode: (code: string) => void,
  onError: (message: string) => void
): () => void {
  let stopped = false
  let stream: MediaStream | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  const stop = (): void => {
    if (stopped) return
    stopped = true
    clearTimeout(timer)
    stream?.getTracks().forEach((track) => track.stop())
    video.pause()
    video.srcObject = null
  }
  const fail = (cause: unknown): void => {
    if (stopped) return
    stop()
    onError(cameraError(cause))
  }
  void (async () => {
    try {
      if (!navigator.mediaDevices?.getUserMedia) throw new Error('Camera unavailable')
      const opened = await navigator.mediaDevices.getUserMedia({
        audio: false, video: { width: { ideal: 1280 }, height: { ideal: 720 } }
      })
      if (stopped) { opened.getTracks().forEach((track) => track.stop()); return }
      stream = opened
      for (const track of opened.getVideoTracks()) {
        track.addEventListener('ended', () => fail(new Error('Camera disconnected')), { once: true })
      }
      video.srcObject = opened
      await video.play()
      if (stopped) return
      const canvas = document.createElement('canvas')
      const context = canvas.getContext('2d', { willReadFrequently: true })
      if (!context) throw new Error('Camera image unavailable')
      const frame = (): void => {
        if (stopped) return
        try {
          if (video.readyState >= 2 && video.videoWidth && video.videoHeight) {
            const scale = Math.min(1, 960 / video.videoWidth)
            canvas.width = Math.round(video.videoWidth * scale)
            canvas.height = Math.round(video.videoHeight * scale)
            context.drawImage(video, 0, 0, canvas.width, canvas.height)
            const pixels = context.getImageData(0, 0, canvas.width, canvas.height)
            const code = jsQR(pixels.data, pixels.width, pixels.height)
            if (code?.data) { stop(); onCode(code.data); return }
          }
          timer = setTimeout(frame, 200)
        } catch (cause) { fail(cause) }
      }
      frame()
    } catch (cause) { fail(cause) }
  })()
  return stop
}
