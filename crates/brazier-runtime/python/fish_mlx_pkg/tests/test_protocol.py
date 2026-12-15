import os
import struct
import tempfile
import unittest

from brazier_fish_mlx.__main__ import (
    EnergyTurnDetector,
    parse_thinker_output,
    pcm16_rms,
    resample_float_to_pcm16,
    verify_snapshot_script,
)


class FishMlxProtocolTests(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
