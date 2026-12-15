# Running extension chat engines

The Runtimes screen in Manage can register a local OpenAI-compatible server on the inference host. The Downloads screen shows the installed recipe's model catalog. Each chat model gets an id of the form `ext:publisher.engine/model-ref` and works through `/v1/models` and `/v1/chat/completions`.

## Try a local installation

On macOS or Linux with Python 3, open **Manage → Runtimes** and open the [local install fixture manifest](../crates/brazier-runtime/tests/fixtures/chat-engine/local-engine.json). Enter the absolute host path to the adjacent `serve.py` in **Executable to copy from host**. Use `demo` as the local model name and an existing directory as its path. The fixture generates deterministic replies and needs no weights.

Review the install plan and confirm. Select `ext:fixture.local-chat/demo` for a chat and expect “fixture reply.” Removing the registration deletes the managed executable. The original source file stays in place.

For your own standalone program, set `install.method` to `local-binary` and put the executable’s lowercase hex SHA-256 in each supported platform’s `executable_sha256`. Supply the source path on the daemon host when reviewing the plan. On confirmation Brazier copies the executable, verifies the copied bytes, and atomically publishes it under its digest in the data directory. After installation the source can be disconnected. Shared libraries and interpreters required by the program must be available on the host.

## Rapid-MLX

On an Apple silicon Mac, select **Rapid-MLX** in **Manage → Runtimes → Extension engines** and click **Download and set up**. Brazier downloads the commit in [the bundled manifest](../engine-extensions/rapid-mlx/engine.json), creates a managed Python 3.12 environment with uv, and installs Rapid-MLX and its runtime dependencies. No executable or checkout path is needed. Git and uv must be installed on the inference host; a packaged Mac app also checks the Homebrew tool locations. Rapid-MLX dependencies follow the constraints at the pinned source revision.

In Downloads, select **Rapid-MLX**, a model and its weights. Review the files and bytes before queueing. **Qwen4-35B-A3B** uses the pinned Rapid-MLX 4-bit MTP checkpoint. **Qwen3-0.6B** is a smaller choice for checking the installation. The upstream Qwen4 alias specifies 48 GB for its normal configuration and 32 GB for SSD offload. Use the 128 GB Mac for the Qwen4 qualification run. [Upstream model definitions](https://github.com/raullenchai/Rapid-MLX/blob/6a2578b6b7daa064c02051699fa9df634b3e9f32/rapid_mlx/aliases.json)

## Strata

Select **Strata** in Runtimes and click **Download and set up**. [The bundled manifest](../engine-extensions/strata/engine.json) supports Apple silicon macOS with Metal and Linux x86_64 with CUDA. Brazier downloads the pinned checkout, installs its pinned Python runtime and build dependencies into an isolated environment, and builds the native engine. macOS requires Command Line Tools and macOS 15 or later; Linux requires a C++ toolchain and an installed CUDA toolkit compatible with the host GPU. Both require Git and uv. Setup does not install system packages or download model weights.

Select a Qwen3.8-Flash-Next quant in Downloads. The recipe includes both required shards. On first launch the packaged adapter prepares the tokenizer and native pack with the pinned checkout's `tools/iq_pack.py`. It starts Strata's HTTP server with the selected shards, a bounded expert cache and a loopback port. The Metal recipe requests expert streaming. Use cold-run read measurements to establish actual SSD use on the qualification host. [Upstream Mac setup](https://github.com/ozabramov/strata/blob/9f7d977d220e9fdf2ec53cf2620cdadac1cfb24e/docs/MAC.md)

The optional **RAM for experts (GiB)** setting gives Strata an expert-residency budget; Strata manages any SSD streaming.

Managed setup keeps source, environment, native artifacts and `setup.log` under `engines/managed/<engine-id>/<manifest-digest>/` in the daemon data directory. Installation publishes the registration only after setup succeeds and verifies the source revision and executable digests. An interrupted setup retries from a clean directory; a completed setup can be reused without downloading again. Removal deletes the managed environment and leaves model weights in the library. These are bundled, ready-to-install manifests; Strata compiles its native engine on the host.

## Authoring and testing

Start with the [fixture manifest](../crates/brazier-runtime/tests/fixtures/chat-engine/engine.json). An external recipe names the platforms it supports, its local executable's argument list, the readiness path, and its protocol. Brazier supplies an ephemeral loopback port. The process receives declared environment entries and individually rendered arguments. Configure the server to bind to `127.0.0.1`. Use `protocol.model_alias` when its chat endpoint expects a fixed model name.

A catalog source declares the Hugging Face repository, the immutable commit, and the byte size and SHA-256 of every selectable file. An option includes all its file references. The catalog entry's `entrypoint` names a file or directory inside the assembled bundle, starting with the source alias. A bundle becomes eligible for chat after all selected files verify. Download jobs persist the revisions, selection and digests for retry.

Validate a package without running it, then use a temporary registration to send a prompt:

```sh
brazierd engine validate engine-extensions/rapid-mlx
brazierd engine run engine-extensions/rapid-mlx \
  --executable /path/to/venv/bin/rapid-mlx \
  --model /absolute/path/to/checkpoint --model-ref local/checkpoint \
  --prompt 'Say hello.'
```

The management API accepts the same manifest as the CLI. Send `{manifest, models: []}` for a managed `recipe`, or `{manifest, executable, models}` for an external or local-binary install, to `POST /api/v1/engines/install-plan`. External recipes with a checkout or native binary also need `engine_dir` and `native_executable`. For a custom text adapter, supply the file contents in `assets` and declare its SHA-256 in `manifest.install.assets`. The returned plan includes normalized host paths and the exact setup commands. Confirm with `{request: plan.package.request, plan_hash: plan.plan_hash}` at `POST /api/v1/engines/install`. The server recalculates the plan before setup. Engine settings are available at `GET/PUT /api/v1/engines/{id}/settings`.

For a managed recipe, set `install.method` to `recipe`, `install.repository` to an HTTPS Git URL, and `install.source_revision` to an immutable commit. Each platform provides `setup` with a `python` version, an `executable` path relative to the installation root, an optional `native_executable` path, and `steps` with `label`, `program` and `args`. Setup creates `source/` and `venv/` automatically, then runs steps from the checkout. Templates support `{source}`, `{venv}`, `{python}` and `{uv}`; commands use separate arguments. `external` and `local-binary` manifests retain the manual review and confirmation flow.

Upgrades use a fresh install plan. Unload the engine, then post the confirmation with an installed `model_ref` to `/api/v1/engines/{id}/upgrade`. A candidate must answer a smoke chat before the registration switches. Keep both external environments available for rollback. Removal unregisters the engine and leaves verified weights in the library.

For an end-to-end run, use an isolated data directory with sufficient disk space:

```sh
python3 qualification/engines/chat.py \
  --daemon target/debug/brazierd --data-dir /path/to/test-data \
  --package engine-extensions/rapid-mlx \
  --catalog-model qwen4-35b-a3b --quant 4bit
```

For Strata, use `--package engine-extensions/strata --catalog-model qwen38-flash-next --quant q2-0`. The runner installs the managed engine before checking queued download, discovery, token streaming, unload, daemon restart and artifact reuse. It emits the model revision and executable digest with the result. External fixture manifests still accept `--executable`, `--checkout` and `--native`. Hardware-specific expert reads and Qwen execution-path measurements require separate evidence.

## Embeddings

Recipes with an OpenAI-compatible embeddings endpoint declare `embeddings` in `kinds`. A client can look up eligible models by checking `operations` in `GET /v1/models`, then submit the public model ID and input to `POST /v1/embeddings`. The daemon accepts text, batches of text, token IDs and batches of token IDs. It checks the returned vector count, indices and dimensions and returns float vectors with the public model ID.

## Community index

The default release browses the bundled recipes. To enable a community feed, the release build supplies `BRAZIER_ENGINE_INDEX_URL` and `BRAZIER_ENGINE_INDEX_PUBLIC_KEYS`. Use an HTTPS URL and comma-separated hex Ed25519 public keys. The response is a JSON envelope containing base64 `payload` and `signature` fields. Sign the exact payload bytes. The payload contains `version: 1` and a `recipes` array. Each entry carries its `id`, the manifest JSON as a string, and the hex SHA-256 digest of that string's UTF-8 bytes. The daemon checks the signature, each digest and the manifest IDs before caching the feed.
