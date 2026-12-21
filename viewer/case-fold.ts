import table from "../core/src/snapshot/case-fold.json";

// Unicode 15 default case folding, shared with CLI search.
const folds: Record<string, string> = table;

export function foldCase(value: string) {
  if (!/[\u0080-\uffff]/.test(value)) {
    return value.toLowerCase();
  }
  let folded = "";
  for (const character of value) {
    folded += folds[character] ?? character;
  }
  return folded;
}
