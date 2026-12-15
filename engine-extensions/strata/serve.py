"""Prepare a pinned two-shard GSQ-RCO bundle and serve it through Strata."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--port", required=True)
    parser.add_argument("--context", required=True)
    parser.add_argument("--expert-ram-gib", type=float)
    options = parser.parse_args()
    checkout = Path.cwd()
    options.work.mkdir(parents=True, exist_ok=True)
    native, = options.model.glob("*/Qwen3.8-Flash-Next-GSQ-RCO-*-00001-of-00002.gguf")
    ple = native.with_name(native.name.replace("00001-of-", "00002-of-"))
    if not ple.is_file():
        parser.error("the selected weights require their matching n-gram shard")
    pack = options.work / "pack"
    if not pack.exists():
        with tempfile.TemporaryDirectory(dir=options.work) as stage:
            output = Path(stage) / "pack"
            subprocess.run([sys.executable, checkout / "tools/iq_pack.py", "--gguf", native,
                            "--out", output], check=True)
            output.rename(pack)
    metal = sys.platform == "darwin"
    args = ["--pack", str(pack), "--native", str(native), "--ple-gguf", str(ple),
            "--expert-profile", str(checkout / "data/expert-profile.bin"),
            "--expert-cache", "64", "--prefill", "auto", "--spec", "0",
            "--max-context", options.context]
    if metal:
        args.append("--mmap-experts")
    config = {"exe": str(options.native), "cwd": str(checkout), "args": args,
              "tokenizer": str(pack / "tokenizer"), "backend": "metal" if metal else "cuda",
              "model_name": "qwen3.8-flash-next", "host": "127.0.0.1",
              "log": str(options.work / "strata.log"), "open_browser": False,
              "env": {"STRATA_METAL_STREAM": "1"} if metal else {}}
    if options.expert_ram_gib is not None:
        if metal:
            config["env"]["STRATA_METAL_ARENA_GB"] = f"{options.expert_ram_gib:g}"
        else:
            args.extend(["--resident-budget-gib", f"{options.expert_ram_gib:g}"])
    config_path = options.work / "server.json"
    config_path.write_text(json.dumps(config))
    os.execv(sys.executable, [sys.executable, "-m", "serve.server", "--engine", "strata",
                              "--config", str(config_path), "--host", "127.0.0.1",
                              "--port", options.port])


if __name__ == "__main__":
    main()
