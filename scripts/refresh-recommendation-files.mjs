// Run when updating model-recipes/recommendations.json. Only fetch public metadata.
import { execFile } from "node:child_process";
import { readFile, writeFile } from "node:fs/promises";
import { promisify } from "node:util";

const recipes = new URL("../model-recipes/", import.meta.url);
const repos = new Set();
function collect(value) {
  if (!value || typeof value !== "object") return;
  if (value.repo_id) repos.add(value.repo_id);
  Object.values(value).forEach(collect);
}
collect(JSON.parse(await readFile(new URL("recommendations.json", recipes))).tiers);

async function snapshot(repo) {
  const url = `https://huggingface.co/api/models/${repo}?blobs=true`;
  const { stdout } = await promisify(execFile)("curl", ["-fsSL", "--retry", "2", url]);
  const { siblings, gated } = JSON.parse(stdout);
  const files = siblings.filter(f => /\.gguf$/i.test(f.rfilename))
    .map(f => [f.rfilename, f.size]);
  if (!files.length || files.some(([, size]) => !Number.isSafeInteger(size) || size <= 0)
      || gated === undefined) throw new Error(`Incomplete metadata for ${repo}`);
  console.log(repo, files.length);
  return [repo, { gated: Boolean(gated), files }];
}

const entries = await Promise.all([...repos].sort().map(snapshot));
await writeFile(new URL("recommendation-files.json", recipes),
  JSON.stringify(Object.fromEntries(entries), null, 2) + "\n");
