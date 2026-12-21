import catalogue from '../../../model-recipes/recommendations.json' with { type: 'json' };

// The names the desktop app shows (apps/gpui/src/domains/models/names.rs): keep the two in step.

type Entry = { repo_id?: string; label?: string; fallback?: Entry | null };
type Tier = { text?: Entry; agent?: Entry; computer_use?: Entry; agent_options?: Entry[] };

const LIBRARY = /^(?:gguf|mlx|mlx-vlm|sdcpp-image|sdcpp-video|whisper|streaming-asr|vllm-omni|fish-mlx|(?:gguf|mlx|mlx-vlm)-ext:\d+):/;

/** The last part of a model id, without its library, `.gguf` and shard number. */
function fileName(id: string): string {
  const last = id.split('/').at(-1) ?? id;
  return last.replace(LIBRARY, '').replace(/(?:-\d+-of-\d+)?\.gguf$/i, '');
}

const base = (repo: string) => fileName(repo).replace(/[-_]gguf$/i, '');
const token = (name: string) => name.replace(/[^a-z0-9]/gi, '').toLowerCase();

const names = new Map<string, string>();
for (const tier of catalogue.tiers as Tier[]) {
  for (const model of [tier.text, tier.agent, tier.computer_use, ...tier.agent_options ?? []]) {
    for (let entry: Entry | null | undefined = model; entry?.repo_id && entry.label; entry = entry.fallback) {
      names.set(token(base(entry.repo_id)), entry.label);
    }
  }
}

/** A repository's name. The Recommended label is used even when another publisher distributes the same model. */
export function modelTitle(repo: string): string {
  const name = base(repo);
  return names.get(token(name)) ?? name.replace(/[-_]/g, ' ');
}

/** A complete precision token, never a model family or parameter count. */
const isQuant = (value: string) =>
  /^(?:BF16|F16|FP16|F32|FP32|FP8|MXFP4|NVFP4|(?:Q|IQ|TQ|PQ|PTQ)\d|[234568]BIT)$/.test(value.replace(/^UD-/, '').split('_')[0]);

function splitQuant(name: string): [string, string | null] {
  for (const { index } of name.matchAll(/[-._ ]/g)) {
    const suffix = name.slice(index + 1).toUpperCase();
    if (isQuant(suffix)) return [name.slice(0, index), suffix];
  }
  return [name, null];
}

const withQuant = (title: string, quant: string | null) =>
  quant ? `${title} · ${quant.replace(/^(\d)BIT$/, '$1-bit')}` : title;

/** A model's name in a list or a title, such as "Inkling 2 Mini · Q4_K_M". `label` is a name its host gives it. */
export function friendlyName(id: string, label?: string): string {
  const file = fileName(id);
  const [stem, stated] = splitQuant(file);
  if (label && label !== id) {
    return stated && !label.toLowerCase().includes(stated.toLowerCase()) ? withQuant(label, stated) : label;
  }
  if (!file || !(/^(?:gguf|gguf-ext|mlx|mlx-vlm|mlx-ext):/.test(id) || /\.gguf$/i.test(id))) return file;
  const parent = id.split('/').at(-2)?.toUpperCase();
  const quant = stated ?? (parent && isQuant(parent) ? parent : null);
  // Managed GGUF ids are owner/repository/[folders/]file. Some publishers abbreviate the file name.
  const repo = /^gguf:[^/]*\/([^/]+)\//.exec(id)?.[1];
  if (repo && isQuant(file.toUpperCase())) return withQuant(modelTitle(repo), file.toUpperCase());
  return withQuant((repo && names.get(token(base(repo)))) || modelTitle(stem), quant);
}
