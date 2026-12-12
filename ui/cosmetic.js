// Executed inside the document's cosmetic stylesheet closure. Only new
// class and ID tokens are matched, never page text or form contents.
const sendTokens = window.__auroraCosmetic;
if (typeof sendTokens !== 'function') return;
const seen = new Set();
const pending = [];
let timer;
function flushTokens() {
  timer = null;
  const classes = [], ids = [];
  let bytes = 0;
  let count = 0;
  while (count < pending.length && count < 512 && bytes < 48000) {
    const token = pending[count++];
    bytes += token.length * 6 + 4;
    (token[0] === '.' ? classes : ids).push(token.slice(1));
  }
  pending.splice(0, count);
  sendTokens(JSON.stringify([classes, ids]));
  if (pending.length) timer = setTimeout(flushTokens, 120);
}
function collectToken(prefix, value) {
  if (!value || value.length > 199 || seen.size >= 16384) return;
  const token = prefix + value;
  if (seen.has(token)) return;
  seen.add(token);
  pending.push(token);
  if (!timer) timer = setTimeout(flushTokens, 90);
}
function collectElement(element) {
  collectToken('#', element.id);
  for (const name of element.classList) collectToken('.', name);
}
function collectTree(root) {
  if (root.nodeType !== Node.ELEMENT_NODE || !root.isConnected) return;
  collectElement(root);
  const tree = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
  while (seen.size < 16384 && tree.nextNode()) collectElement(tree.currentNode);
}
const observer = new MutationObserver(records => {
  const roots = new Set();
  for (const record of records) {
    if (record.type === 'attributes') collectElement(record.target);
    else for (const child of record.addedNodes) if (child.nodeType === 1) roots.add(child);
  }
  for (const root of roots) if (!roots.has(root.parentElement)) collectTree(root);
  if (seen.size >= 16384) observer.disconnect();
});
observer.observe(document, { subtree: true, childList: true, attributeFilter: ['class', 'id'] });
collectTree(document.documentElement);
