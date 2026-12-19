import os
import struct
import tempfile
import unittest

from brazier_fish_mlx.__main__ import (
    EnergyTurnDetector,
    FishMlxEngine,
    _serve,
    parse_thinker_output,
    pcm16_rms,
    resample_float_to_pcm16,
    verify_snapshot_script,
)


class FishMlxProtocolTests(unittest.TestCase):
    def test_missing_talker_prevents_silent_startup(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "S2-Pro"):
            FishMlxEngine(".")

    def test_parses_tool_call_and_strips_thinking(self) -> None:
        raw = (
            "<think>\nNeed to check weather.\n</think>\n\n"
            "Let me check that for you.\n\n"
            "<tool_call>\n"
            "<function=get_weather>\n"
            "<parameter=city>\nDenver\n</parameter>\n"
            "<parameter=days>\n3\n</parameter>\n"
            "</function>\n"
            "</tool_call><|im_end|>"
        )
        spoken, calls = parse_thinker_output(raw)
        self.assertEqual(spoken, "Let me check that for you.")
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0]["name"], "get_weather")
        self.assertEqual(calls[0]["arguments"], '{"city": "Denver", "days": 3}')
        self.assertTrue(calls[0]["call_id"].startswith("call_"))

    def test_energy_turn_detector_commits_after_silence(self) -> None:
        vad = EnergyTurnDetector(rms_threshold=0.05, silence_ms=200, min_speech_ms=100)
        loud = struct.pack("<1600h", *([6000] * 1600))  # 100 ms
        quiet = struct.pack("<1600h", *([0] * 1600))  # 100 ms
        self.assertGreater(pcm16_rms(loud), 0.1)
        self.assertIsNone(vad.push(loud))
        self.assertIsNone(vad.push(loud))
        self.assertIsNone(vad.push(quiet))
        utterance = vad.push(quiet)
        self.assertIsNotNone(utterance)
        self.assertEqual(len(utterance), len(loud) * 2 + len(quiet) * 2)

    def test_resamples_float_audio_to_44100_pcm16(self) -> None:
        samples = [0.0, 0.5, -0.5, 0.0]
        pcm = resample_float_to_pcm16(samples, 22050, 44100)
        self.assertEqual(len(pcm), 8 * 2)

    def test_verify_snapshot_script_rejects_tampered_or_unpinned_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with open(os.path.join(tmp, "audio_encoder.py"), "wb") as fh:
                fh.write(b"print('tampered')\n")
            with self.assertRaises(RuntimeError):
                verify_snapshot_script(tmp, "audio_encoder.py")
            with self.assertRaises(RuntimeError):
                verify_snapshot_script(tmp, "evil.py")


class FishMlxRealtimeProtocolTests(unittest.IsolatedAsyncioTestCase):
    async def test_text_response_emits_transcript_done_before_response_done(self) -> None:
        import asyncio
        import socket
        import threading

        import aiohttp

        threads = []

        class FakeEngine:
            _talker = object()

            def __init__(self):
                threads.append(threading.get_ident())

            def generate(self, _messages, _tools, _audio_turn):
                threads.append(threading.get_ident())
                return "Hello from Fish."

            def synthesize(self, _text):
                threads.append(threading.get_ident())
                return struct.pack("<2h", 512, -512)

        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        server = asyncio.create_task(_serve(FakeEngine, "127.0.0.1", port))
        session = aiohttp.ClientSession()
        try:
            for _ in range(10):
                if server.done():
                    await server
                try:
                    ws = await asyncio.wait_for(
                        session.ws_connect(
                            f"http://127.0.0.1:{port}/v1/realtime?duplex=1"
                        ),
                        timeout=1,
                    )
                    break
                except (aiohttp.ClientError, asyncio.TimeoutError):
                    await asyncio.sleep(0.01)
            else:
                self.fail("Fish MLX test server did not start")

            self.assertEqual((await ws.receive_json())["type"], "session.created")
            await ws.send_json({"type": "response.create"})
            events = [(await ws.receive_json())["type"] for _ in range(4)]
            self.assertEqual(
                events,
                [
                    "response.audio_transcript.delta",
                    "response.audio_transcript.done",
                    "response.audio.delta",
                    "response.done",
                ],
            )
            self.assertEqual(threads, [threads[0]] * 3)
            self.assertNotEqual(threads[0], threading.get_ident())
            await ws.close()
        finally:
            await session.close()
            server.cancel()
            try:
                await server
            except asyncio.CancelledError:
                pass


if __name__ == "__main__":
    unittest.main()
