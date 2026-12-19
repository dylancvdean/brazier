"""Experimental Apple Silicon MLX realtime voice server for Fish Realtime1-Mini.

Exposes the same OpenAI Realtime duplex WebSocket subset used by Brazier's
vLLM-Omni transport (`/health` + `/v1/realtime?duplex=1`) so GPUI voice and
native tool calling work unchanged on Apple Silicon.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import importlib.util
import json
import math
import os
import re
import shutil
import struct
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from functools import partial
from typing import Any, Callable

# Pinned SHA-256 digests for the helper scripts bundled in
# `pratikgx/realtime1-mini-thinker-mlx-4bit`. Refusing unverified Python files
# prevents downloaded snapshots from executing arbitrary publisher code.
TRUSTED_SNAPSHOT_SCRIPT_SHA256: dict[str, str] = {
    "audio_encoder.py": (
        "d3221f3c5c943ab9a4e84ed7cc35c89fcf977eefc04abe9f44c52b8489cf8361"
    ),
    "fish_mel.py": (
        "30e33cac8119bb6ff9cf5f7c1eb9c142c0391188180c03ebda748a8c3d590de6"
    ),
    "fish_omni_shim.py": (
        "57b6201fe7cea667d6f72498cb7a4836ff8faa4a4c7080cc961fc42d2cf9a2e0"
    ),
}


def verify_snapshot_script(model_dir: str, filename: str) -> str:
    expected = TRUSTED_SNAPSHOT_SCRIPT_SHA256.get(filename)
    if expected is None:
        raise RuntimeError(f"Refusing to execute unpinned snapshot script: {filename}")
    path = os.path.join(model_dir, filename)
    if not os.path.isfile(path):
        raise RuntimeError(f"Missing required Fish MLX snapshot script: {path}")
    with open(path, "rb") as fh:
        digest = hashlib.sha256(fh.read()).hexdigest()
    if digest != expected:
        raise RuntimeError(
            f"Refusing to execute unverified Fish MLX script {filename} "
            f"(sha256={digest}, expected={expected})"
        )
    return path


def _load_verified_module(model_dir: str, module_name: str, filename: str) -> Any:
    path = verify_snapshot_script(model_dir, filename)
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Unable to load Fish MLX module {filename}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module

INPUT_SAMPLE_RATE = 16_000
OUTPUT_SAMPLE_RATE = 44_100
AUDIO_PAD_TOKEN = 248076
EOS_TOKEN = 248046
AUDIO_CHUNK_SAMPLES = 4410  # 100 ms at 44.1 kHz

_THINK_BLOCK_RE = re.compile(r"<think>.*?</think>", re.DOTALL)
_TOOL_CALL_RE = re.compile(r"<tool_call>\s*(.*?)\s*</tool_call>", re.DOTALL)
_FUNCTION_RE = re.compile(
    r"<function=([^>\s]+)>\s*(.*?)\s*</function>", re.DOTALL
)
_PARAM_RE = re.compile(
    r"<parameter=([^>\s]+)>\s*(.*?)\s*</parameter>", re.DOTALL
)


def _coerce_param_value(raw: str) -> Any:
    value = raw.strip()
    if not value:
        return ""
    if value in ("true", "false", "null") or value[0] in "{[\"-0123456789":
        try:
            return json.loads(value)
        except Exception:
            return value
    return value


def parse_thinker_output(raw_text: str) -> tuple[str, list[dict[str, Any]]]:
    """Strip `<think>` reasoning and extract Fish/Qwen XML `<tool_call>` blocks.

    Returns `(spoken_text, tool_calls)` where each tool call has
    `{"call_id", "name", "arguments"}`.
    """
    cleaned = _THINK_BLOCK_RE.sub("", raw_text)
    if "<think>" in cleaned:
        cleaned = cleaned.split("<think>", 1)[0]

    tool_calls: list[dict[str, Any]] = []
    for match in _TOOL_CALL_RE.finditer(cleaned):
        body = match.group(1)
        for fn_match in _FUNCTION_RE.finditer(body):
            name = fn_match.group(1).strip()
            if not name:
                continue
            params: dict[str, Any] = {}
            for p_match in _PARAM_RE.finditer(fn_match.group(2)):
                key = p_match.group(1).strip()
                if key:
                    params[key] = _coerce_param_value(p_match.group(2))
            tool_calls.append(
                {
                    "call_id": f"call_{uuid.uuid4().hex[:12]}",
                    "name": name,
                    "arguments": json.dumps(params),
                }
            )

    spoken = _TOOL_CALL_RE.sub("", cleaned)
    spoken = spoken.replace("<|im_end|>", "").replace("<|endoftext|>", "").strip()
    return spoken, tool_calls


def pcm16_rms(pcm_bytes: bytes) -> float:
    """Compute normalized RMS amplitude in [0.0, 1.0] for mono PCM16LE bytes."""
    count = len(pcm_bytes) // 2
    if count == 0:
        return 0.0
    samples = struct.unpack(f"<{count}h", pcm_bytes[: count * 2])
    total = sum((s / 32768.0) ** 2 for s in samples)
    return math.sqrt(total / count)


def resample_float_to_pcm16(
    samples: list[float], source_rate: int, target_rate: int = OUTPUT_SAMPLE_RATE
) -> bytes:
    """Linearly resample mono float audio in [-1, 1] to PCM16LE bytes."""
    if not samples or source_rate <= 0:
        return b""
    if source_rate == target_rate or len(samples) == 1:
        out = samples
    else:
        ratio = source_rate / float(target_rate)
        out_len = max(1, int(round(len(samples) / ratio)))
        last = len(samples) - 1
        out = []
        for i in range(out_len):
            pos = i * ratio
            idx = min(int(pos), last)
            nxt = min(idx + 1, last)
            frac = pos - idx
            out.append(samples[idx] * (1.0 - frac) + samples[nxt] * frac)
    clipped = [max(-32768, min(32767, int(round(v * 32767.0)))) for v in out]
    return struct.pack(f"<{len(clipped)}h", *clipped)


@dataclass
class EnergyTurnDetector:
    """Lightweight energy-based end-of-turn detector for 16 kHz mono PCM16."""

    rms_threshold: float = 0.015
    silence_ms: int = 700
    min_speech_ms: int = 200
    max_utterance_ms: int = 30_000

    def __post_init__(self) -> None:
        self._buf = bytearray()
        self._in_speech = False
        self._speech_ms = 0.0
        self._silence_ms = 0.0

    def clear(self) -> None:
        self._buf.clear()
        self._in_speech = False
        self._speech_ms = 0.0
        self._silence_ms = 0.0

    def push(self, pcm_bytes: bytes) -> bytes | None:
        """Append 16 kHz PCM16LE audio and return a completed utterance if ready."""
        if not pcm_bytes:
            return None
        chunk_ms = (len(pcm_bytes) / 2.0) * 1000.0 / INPUT_SAMPLE_RATE
        level = pcm16_rms(pcm_bytes)
        if level >= self.rms_threshold:
            self._in_speech = True
            self._silence_ms = 0.0
            self._speech_ms += chunk_ms
            self._buf.extend(pcm_bytes)
        elif self._in_speech:
            self._silence_ms += chunk_ms
            self._buf.extend(pcm_bytes)
        else:
            # Keep a short pre-roll (up to 240 ms) so word onsets aren't clipped.
            self._buf.extend(pcm_bytes)
            max_preroll = int(INPUT_SAMPLE_RATE * 2 * 0.24)
            if len(self._buf) > max_preroll:
                del self._buf[: len(self._buf) - max_preroll]
            return None

        total_ms = (len(self._buf) / 2.0) * 1000.0 / INPUT_SAMPLE_RATE
        if total_ms >= self.max_utterance_ms or (
            self._silence_ms >= self.silence_ms
        ):
            return self.commit()
        return None

    def commit(self) -> bytes | None:
        if not self._buf or self._speech_ms < self.min_speech_ms:
            self.clear()
            return None
        utterance = bytes(self._buf)
        self.clear()
        return utterance


class FishMlxEngine:
    """Loads `pratikgx/realtime1-mini-thinker-mlx-4bit` and S2-Pro MLX."""

    def __init__(
        self,
        model_dir: str,
        talker_dir: str | None = None,
        enable_thinking: bool = False,
        max_tokens: int = 512,
    ) -> None:
        self.model_dir = os.path.abspath(model_dir)
        self.talker_dir = os.path.abspath(talker_dir) if talker_dir else None
        if not self.talker_dir or not os.path.isdir(self.talker_dir):
            raise RuntimeError("Fish MLX requires an installed S2-Pro speech model (--talker)")
        self.enable_thinking = enable_thinking
        self.max_tokens = max_tokens
        self._load()

    def _load(self) -> None:
        import mlx.core as mx
        import mlx_lm
        from transformers import AutoTokenizer

        shim_src = verify_snapshot_script(self.model_dir, "fish_omni_shim.py")
        shim_dst = os.path.join(
            os.path.dirname(mlx_lm.__file__), "models", "fish_omni.py"
        )
        if not os.path.exists(shim_dst):
            shutil.copy(shim_src, shim_dst)

        audio_encoder_mod = _load_verified_module(
            self.model_dir, "_brazier_fish_audio_encoder", "audio_encoder.py"
        )
        fish_mel_mod = _load_verified_module(
            self.model_dir, "_brazier_fish_mel", "fish_mel.py"
        )
        load_encoder = audio_encoder_mod.load_encoder
        out_len = audio_encoder_mod.out_len
        log_mel = fish_mel_mod.log_mel
        from mlx_lm import load as load_lm
        from mlx_lm.models.cache import make_prompt_cache

        self._mx = mx
        self._log_mel = log_mel
        self._out_len = out_len
        self._make_prompt_cache = make_prompt_cache
        self._tokenizer = AutoTokenizer.from_pretrained(self.model_dir)
        self._model, _ = load_lm(self.model_dir)
        self._encoder = load_encoder(
            os.path.join(self.model_dir, "audio_encoder.safetensors")
        )
        self._lm = self._model.language_model.model

        from mlx_audio.tts.utils import load_model as load_tts

        try:
            self._talker = load_tts(self.talker_dir)
        except Exception as exc:
            raise RuntimeError(f"Failed to load S2-Pro at {self.talker_dir}: {exc}") from exc

    def encode_audio(self, audio_pcm16: bytes) -> tuple[int, Any] | None:
        import numpy as np

        pcm = (
            np.frombuffer(audio_pcm16, dtype=np.int16).astype(np.float32) / 32768.0
        )
        if len(pcm) < 400:
            return None
        n_audio = int(self._out_len((len(pcm) - 400) // 160 + 1))
        if n_audio <= 0:
            return None
        feats = self._encoder(self._mx.array(self._log_mel(pcm)))
        self._mx.eval(feats)
        return n_audio, feats

    def generate(
        self,
        messages: list[dict[str, Any]],
        tools: list[dict[str, Any]],
        audio_turn: tuple[int, Any] | None = None,
    ) -> str:
        import numpy as np

        mx = self._mx
        convo: list[dict[str, Any]] = []
        feats_list: list[Any] = []
        total_audio = 0

        for msg in messages:
            encoded = msg.get("_audio")
            if encoded is not None:
                n_audio, feats = encoded
                audio_tag = (
                    "<|audio_start|>"
                    + "<|audio_pad|>" * n_audio
                    + "<|audio_end|>"
                )
                convo.append({"role": msg["role"], "content": audio_tag})
                feats_list.append(feats)
                total_audio += n_audio
            else:
                convo.append({k: v for k, v in msg.items() if k != "_audio"})

        if audio_turn is not None:
            n_audio, feats = audio_turn
            audio_tag = (
                "<|audio_start|>" + "<|audio_pad|>" * n_audio + "<|audio_end|>"
            )
            convo.append({"role": "user", "content": audio_tag})
            feats_list.append(feats)
            total_audio += n_audio

        template_kwargs: dict[str, Any] = {
            "add_generation_prompt": True,
            "tokenize": False,
        }
        if not self.enable_thinking:
            template_kwargs["enable_thinking"] = False
        if tools:
            template_kwargs["tools"] = tools

        prompt = self._tokenizer.apply_chat_template(convo, **template_kwargs)
        ids = self._tokenizer(prompt, add_special_tokens=False)["input_ids"]
        ids_np = np.array(ids)
        ids_mx = mx.array(ids)[None]
        cache = self._make_prompt_cache(self._model)

        if feats_list and total_audio > 0:
            all_feats = (
                feats_list[0]
                if len(feats_list) == 1
                else mx.concatenate(feats_list, axis=0)
            )
            emb = self._lm.embed_tokens(ids_mx)
            mask = ids_np == AUDIO_PAD_TOKEN
            if mask.any():
                sel = np.clip(np.cumsum(mask) - 1, 0, total_audio - 1)
                emb = mx.where(
                    mx.array(mask)[None, :, None],
                    all_feats[mx.array(sel)][None],
                    emb,
                )
            logits = self._model(ids_mx, cache=cache, input_embeddings=emb)
        else:
            logits = self._model(ids_mx, cache=cache)

        y = mx.argmax(logits[:, -1, :], axis=-1)
        mx.eval(y)
        out = [int(y.item())]
        while len(out) < self.max_tokens and out[-1] != EOS_TOKEN:
            y = mx.argmax(self._model(y[:, None], cache=cache)[:, -1, :], axis=-1)
            mx.eval(y)
            out.append(int(y.item()))

        return self._tokenizer.decode(
            [tok for tok in out if tok != EOS_TOKEN],
            skip_special_tokens=False,
        )

    def synthesize(self, text: str) -> bytes:
        if not text.strip():
            return b""
        chunks: list[float] = []
        sample_rate = getattr(self._talker, "sample_rate", OUTPUT_SAMPLE_RATE)
        for result in self._talker.generate(text=text):
            audio = getattr(result, "audio", result)
            sr = getattr(result, "sample_rate", None)
            if sr:
                sample_rate = int(sr)
            arr = audio.tolist() if hasattr(audio, "tolist") else list(audio)
            if arr and isinstance(arr[0], list):
                arr = arr[0]
            chunks.extend(float(v) for v in arr)
        return resample_float_to_pcm16(chunks, int(sample_rate), OUTPUT_SAMPLE_RATE)


async def _serve(
    load_engine: Callable[[], FishMlxEngine], host: str, port: int
) -> None:
    # MLX streams are thread-local. S2-Pro retains a stream created during
    # loading, so construct the models on the same worker that runs every turn.
    with ThreadPoolExecutor(max_workers=1) as executor:
        engine = await asyncio.get_running_loop().run_in_executor(executor, load_engine)
        await _serve_loaded(engine, executor, host, port)


async def _serve_loaded(
    engine: FishMlxEngine, executor: ThreadPoolExecutor, host: str, port: int
) -> None:
    from aiohttp import WSMsgType, web

    async def health(_request: web.Request) -> web.Response:
        return web.json_response(
            {
                "status": "ok",
                "engine": "fish-mlx",
                "talker_loaded": engine._talker is not None,
            }
        )

    async def realtime_ws(request: web.Request) -> web.WebSocketResponse:
        ws = web.WebSocketResponse(max_msg_size=16 * 1024 * 1024)
        await ws.prepare(request)

        instructions = "You are a helpful voice assistant."
        tools: list[dict[str, Any]] = []
        history: list[dict[str, Any]] = []
        vad = EnergyTurnDetector()
        cancel_generation = False
        active_turn: asyncio.Task[None] | None = None
        loop = asyncio.get_running_loop()

        async def send_event(payload: dict[str, Any]) -> None:
            if not ws.closed:
                await ws.send_str(json.dumps(payload))

        async def cancel_active_turn() -> None:
            nonlocal active_turn, cancel_generation
            cancel_generation = True
            if active_turn is not None and not active_turn.done():
                active_turn.cancel()
                try:
                    await active_turn
                except asyncio.CancelledError:
                    pass
            active_turn = None

        async def run_turn(audio_pcm16: bytes | None) -> None:
            nonlocal cancel_generation
            cancel_generation = False
            try:
                if audio_pcm16:
                    audio_turn = await loop.run_in_executor(
                        executor, engine.encode_audio, audio_pcm16
                    )
                    if audio_turn is not None:
                        # Record the user's spoken turn before generation starts so
                        # an interrupting response.create (e.g. a returning tool
                        # result) never discards the question.
                        history.append(
                            {"role": "user", "content": "", "_audio": audio_turn}
                        )
                        audio_indices = [
                            idx
                            for idx, item in enumerate(history)
                            if "_audio" in item
                        ]
                        for stale_idx in audio_indices[:-6]:
                            history[stale_idx] = {
                                "role": "user",
                                "content": "[earlier spoken audio turn]",
                            }
                        if len(history) > 24:
                            del history[: len(history) - 24]
                if cancel_generation:
                    return
                messages = [{"role": "system", "content": instructions}, *history]
                raw = await loop.run_in_executor(
                    executor, engine.generate, messages, tools, None
                )
                if cancel_generation:
                    return
                spoken, tool_calls = parse_thinker_output(raw)

                if spoken:
                    await send_event(
                        {"type": "response.audio_transcript.delta", "delta": spoken}
                    )
                    await send_event(
                        {
                            "type": "response.audio_transcript.done",
                            "transcript": spoken,
                        }
                    )

                dispatched_tool_calls: list[dict[str, Any]] = []
                for tc in tool_calls:
                    if cancel_generation or ws.closed:
                        break
                    await send_event(
                        {
                            "type": "response.function_call_arguments.done",
                            "call_id": tc["call_id"],
                            "name": tc["name"],
                            "arguments": tc["arguments"],
                        }
                    )
                    dispatched_tool_calls.append(
                        {
                            "function": {
                                "name": tc["name"],
                                "arguments": json.loads(tc["arguments"]),
                            }
                        }
                    )

                assistant_msg: dict[str, Any] = {
                    "role": "assistant",
                    "content": spoken,
                }
                if dispatched_tool_calls:
                    assistant_msg["tool_calls"] = dispatched_tool_calls
                history.append(assistant_msg)
                if len(history) > 24:
                    del history[: len(history) - 24]

                if spoken and not cancel_generation:
                    pcm_out = await loop.run_in_executor(
                        executor, engine.synthesize, spoken
                    )
                    if not pcm_out and not cancel_generation:
                        raise RuntimeError("Fish S2-Pro produced no speech audio")
                    if not cancel_generation:
                        step = AUDIO_CHUNK_SAMPLES * 2
                        # Send a small initial jitter buffer (400 ms) then pace
                        # subsequent frames near real-time so GPUI's bounded
                        # playback queue never drops chunks on longer replies and
                        # response.cancel / barge-in interrupts playback cleanly.
                        jitter_chunks = 4
                        for chunk_idx, offset in enumerate(
                            range(0, len(pcm_out), step)
                        ):
                            if cancel_generation or ws.closed:
                                break
                            chunk = pcm_out[offset : offset + step]
                            await send_event(
                                {
                                    "type": "response.audio.delta",
                                    "delta": base64.b64encode(chunk).decode("ascii"),
                                }
                            )
                            if (
                                chunk_idx + 1 >= jitter_chunks
                                and offset + step < len(pcm_out)
                            ):
                                chunk_secs = (len(chunk) // 2) / OUTPUT_SAMPLE_RATE
                                await asyncio.sleep(chunk_secs * 0.9)

                if not cancel_generation:
                    await send_event({"type": "response.done"})
            except asyncio.CancelledError:
                return
            except Exception as exc:
                await send_event(
                    {"type": "error", "error": {"message": str(exc)}}
                )
                await send_event({"type": "response.done"})

        async def start_turn(audio_pcm16: bytes | None) -> None:
            nonlocal active_turn
            await cancel_active_turn()
            active_turn = asyncio.create_task(run_turn(audio_pcm16))

        await send_event({"type": "session.created", "session": {"engine": "fish-mlx"}})

        try:
            async for msg in ws:
                if msg.type != WSMsgType.TEXT:
                    continue
                try:
                    event = json.loads(msg.data)
                except Exception:
                    continue
                kind = event.get("type")
                if kind == "session.update":
                    sess = event.get("session") or {}
                    if (
                        isinstance(sess.get("instructions"), str)
                        and sess["instructions"].strip()
                    ):
                        instructions = sess["instructions"].strip()
                    if isinstance(sess.get("tools"), list):
                        tools = sess["tools"]
                    await send_event({"type": "session.updated"})
                elif kind == "input_audio_buffer.append":
                    b64 = event.get("audio")
                    if isinstance(b64, str) and b64:
                        try:
                            pcm = base64.b64decode(b64)
                        except Exception:
                            continue
                        utterance = vad.push(pcm)
                        if utterance is not None:
                            await start_turn(utterance)
                elif kind == "input_audio_buffer.commit":
                    utterance = vad.commit()
                    if utterance is not None:
                        await start_turn(utterance)
                elif kind == "input_audio_buffer.clear":
                    vad.clear()
                elif kind == "response.cancel":
                    await cancel_active_turn()
                elif kind == "conversation.item.create":
                    item = event.get("item") or {}
                    if item.get("type") == "function_call_output":
                        output = item.get("output", "")
                        history.append({"role": "tool", "content": str(output)})
                elif kind == "response.create":
                    await start_turn(None)
        finally:
            await cancel_active_turn()

        return ws

    app = web.Application()
    app.router.add_get("/health", health)
    app.router.add_get("/v1/realtime", realtime_ws)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, host, port)
    await site.start()
    try:
        await asyncio.Event().wait()
    finally:
        await runner.cleanup()


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(
        description="Brazier experimental Fish Realtime1-Mini MLX voice server"
    )
    parser.add_argument("--model", required=True, help="Path to MLX Thinker snapshot")
    parser.add_argument(
        "--talker", required=True, help="Path to MLX S2-Pro snapshot"
    )
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8091)
    parser.add_argument("--think", action="store_true")
    parser.add_argument("--max-tokens", type=int, default=512)
    args = parser.parse_args(argv)

    load_engine = partial(
        FishMlxEngine,
        model_dir=args.model,
        talker_dir=args.talker,
        enable_thinking=args.think,
        max_tokens=args.max_tokens,
    )
    asyncio.run(_serve(load_engine, args.host, args.port))


if __name__ == "__main__":
    main()
