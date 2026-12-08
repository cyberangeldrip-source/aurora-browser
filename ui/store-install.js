// Runs before the store's click handlers, in the main document only.
(() => {
  if (location.origin !== 'https://chromewebstore.google.com' || window !== window.top) return;
  const action = /(?:^|;)\s*click:h5M12e(?:;|$)/;
  const installLabel = /^(install|add to (chrome|edge)|установить|добавить в (chrome|edge))$/i;
  window.addEventListener('click', event => {
    if (!event.isTrusted || event.button !== 0) return;
    const detail = location.pathname.match(/^\/detail\/(?:[^/]+\/)?([a-p]{32})\/?$/);
    if (!detail) return;
    const button = event.composedPath().find(node => node instanceof HTMLButtonElement);
    if (!button || button.disabled) return;
    const label = button.textContent.trim();
    const localized = installLabel.test(label) || installLabel.test(button.getAttribute('aria-label') ?? '');
    const storeAction = button.getAttribute('jscontroller') === 'O626Fe'
      && action.test(button.getAttribute('jsaction') ?? '')
      && !/(remove|uninstall|удалить)/i.test(label);
    if (!localized && !storeAction) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    location.assign('/_aurora_install/' + detail[1]);
  }, true);
})();
