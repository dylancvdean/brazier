/** Anchor one disclosure at the first reasoning step of each user turn. */
export function turnReasoning<T>(rows: readonly T[], describe: (row: T) =>
  { key: string; role: string; reasoning?: string } | undefined): Map<string, string> {
  const byTurn = new Map<string, string[]>();
  let current: string[] | undefined;
  for (const row of rows) {
    const step = describe(row);
    if (!step) continue;
    if (step.role === 'user') current = undefined;
    const text = step.reasoning?.trim();
    if (step.role !== 'assistant' || !text) continue;
    if (!current) byTurn.set(step.key, current = []);
    current.push(text);
  }
  return new Map(Array.from(byTurn, ([key, steps]) => [key, steps.join('\n\n')]));
}
