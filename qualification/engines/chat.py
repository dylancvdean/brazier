"""Exercise a recipe through an isolated daemon, its download queue and public chat API."""
import argparse
import json
import platform
import signal
import subprocess
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from pathlib import Path


@contextmanager
def daemon(binary, data_dir):
    with (data_dir / "qualification-daemon.log").open("a") as log:
        process = subprocess.Popen([binary, "--data-dir", data_dir, "--port", "0"],
                                   stdout=subprocess.PIPE, stderr=log, text=True)
        try:
            line = process.stdout.readline()
            if not line.startswith("BRAZIER_READY "):
                raise RuntimeError(f"daemon failed to start; see {log.name}")
            ready = json.loads(line.removeprefix("BRAZIER_READY "))
            yield ready["address"], ready["api_key"]
        finally:
            process.send_signal(signal.SIGTERM)
            process.wait(timeout=30)
            process.stdout.close()


def call(connection, route, body=None, method=None, stream=False):
    address, key = connection
    request = urllib.request.Request(address + route, method=method,
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
        data=json.dumps(body).encode() if body is not None else None)
    try:
        with urllib.request.urlopen(request, timeout=1800) as response:
            if not stream:
                return json.load(response)
            text = []
            for raw in response:
                if not raw.startswith(b"data:"):
                    continue
                payload = raw[5:].strip()
                if payload == b"[DONE]":
                    if not text:
                        raise RuntimeError("stream ended without content or reasoning")
                    return "".join(text)
                event = json.loads(payload)
                if "error" in event:
                    raise RuntimeError(event["error"])
                for choice in event.get("choices", []):
                    delta = choice.get("delta", {})
                    for field in ("content", "reasoning_content"):
                        if delta.get(field):
                            text.append(delta[field])
            raise RuntimeError("stream ended without a terminal event")
    except urllib.error.HTTPError as exc:
        raise RuntimeError(f"{route} returned {exc.code}: {exc.read().decode()}") from exc


def run(args):
    manifest = json.loads((args.package / "engine.json").read_text())
    engine = manifest["id"]
    route = f"/api/v1/engines/{engine}/models/download"
    selection = {"model": args.catalog_model, "choices": {"quant": [args.quant]}}
    data_dir = args.data_dir.absolute()
    data_dir.mkdir(parents=True, exist_ok=True)
    registration = {"manifest": manifest, "executable": str(args.executable.absolute()) if args.executable else "", "models": [],
                    "engine_dir": str(args.checkout.absolute()) if args.checkout else None,
                    "native_executable": str(args.native.absolute()) if args.native else None}
    with daemon(args.daemon, data_dir) as host:
        inventory = call(host, "/api/v1/engines")
        packages = [p for p in inventory["extensions"] if p["request"]["manifest"]["id"] == engine]
        plan = call(host, "/api/v1/engines/install-plan", registration)
        if packages:
            package = packages[0]
            if package["request"] != plan["package"]["request"]:
                raise RuntimeError("qualification data directory contains a different package or executable")
        else:
            package = call(host, "/api/v1/engines/install", {"request": registration, "plan_hash": plan["plan_hash"]})
        plan = call(host, route + "-plan", selection)
        print(f"Downloading {plan['bytes_to_fetch']:,} bytes to {data_dir}", flush=True)
        job = call(host, route, {"selection": selection, "plan_hash": plan["plan_hash"]})
        deadline = time.monotonic() + args.download_timeout
        while time.monotonic() < deadline:
            jobs = call(host, "/api/v1/models/downloads")["data"]
            row = next(j for j in jobs if j["id"] == job["job_id"])
            if row["status"] == "completed":
                break
            if row["status"] in ("failed", "cancelled", "paused"):
                raise RuntimeError(f"download {row['status']}: {row.get('error')}")
            time.sleep(1)
        else:
            raise TimeoutError("model download timed out")
        models = call(host, "/v1/models")["data"]
        matches = [m for m in models if m["id"].startswith(f"ext:{engine}/{args.catalog_model}/")]
        if len(matches) != 1:
            raise RuntimeError("use a dedicated qualification directory with one selection of this model")
        model = matches[0]["id"]
        chat = {"model": model, "stream": True, "max_tokens": 32,
                "messages": [{"role": "user", "content": "Reply with one word: hello."}]}
        print("Running chat through brazierd", flush=True)
        first = call(host, "/v1/chat/completions", chat, stream=True)
        call(host, "/api/v1/models/loaded", method="DELETE")
    with daemon(args.daemon, data_dir) as host:
        reused = call(host, route + "-plan", selection)
        if reused["bytes_to_fetch"] != 0:
            raise RuntimeError("verified weights were not reused")
        second = call(host, "/v1/chat/completions", chat, stream=True)
    return {"operation": "chat", "engine": engine, "version": manifest["version"],
            "platform": platform.platform(), "architecture": platform.machine(),
            "executable_sha256": package["executable_sha256"], "native_sha256": package.get("native_sha256"),
            "model": model, "sources": sorted({(f["repo"], f["revision"]) for f in plan["bundle"]["files"]}),
            "selection": selection, "first_response": first, "after_restart": second,
            "reuse_bytes_to_fetch": reused["bytes_to_fetch"]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("daemon", "data-dir", "package"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--executable", type=Path)
    parser.add_argument("--catalog-model", required=True)
    parser.add_argument("--quant", required=True)
    parser.add_argument("--checkout", type=Path)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--download-timeout", type=int, default=14400)
    print(json.dumps(run(parser.parse_args()), indent=2))
