export function el<K extends keyof HTMLElementTagNameMap>(
  parent: Element,
  tag: K,
  text?: string,
  cls?: string,
) {
  const node = document.createElement(tag);
  if (text !== undefined) {
    node.textContent = text;
  }
  if (cls) {
    node.className = cls;
  }
  parent.append(node);
  return node;
}

export function button(
  parent: Element,
  label: string,
  fn: (event: MouseEvent) => void,
  cls?: string,
  active?: boolean,
) {
  const node = el(parent, "button", label, cls);
  node.onclick = fn;
  if (active !== undefined) {
    node.setAttribute("aria-pressed", String(active));
  }
  return node;
}
