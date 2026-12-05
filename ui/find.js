'use strict';

let findTab;
let findRevision = 0;
let findTimer;

function findPanel() { return $('find-panel'); }

function showFindMatches(count = 0, text = '') {
  $('find-count').textContent = text;
  $('find-previous').disabled = count <= 0;
  $('find-next').disabled = count <= 0;
}

function updateFindStatus(status) {
  if (status.tab !== findTab || status.revision !== findRevision) return;
  showFindMatches(status.count, status.failed ? 'Поиск недоступен'
    : status.count > 0 ? status.index + ' / ' + status.count : 'Ничего не найдено');
}

function closeFind(restorePage = false) {
  if (findPanel().hidden) return;
  const tab = findTab;
  findTab = undefined;
  findRevision++;
  clearTimeout(findTimer);
  findPanel().hidden = true;
  run('find_page', { tab, action: { type: 'stop' } });
  setLayer();
  if (restorePage && tab === state.activeTabId) run('activate_tab', { id: tab });
}

async function openFind() {
  if (!isWindows || !state.activeTabId) return;
  if (findPanel().hidden) {
    closeLayer();
    findTab = state.activeTabId;
    findPanel().hidden = false;
    $('find-query').value = '';
    showFindMatches();
    setLayer();
  }
  const tab = findTab;
  const field = $('find-query');
  field.disabled = false;
  await run('focus_chrome');
  if (findTab !== tab) return;
  field.focus({ preventScroll: true });
  field.select();
  const supported = await run('find_page', { tab, action: { type: 'check' } });
  if (findTab === tab && supported === false) {
    field.disabled = true;
    showFindMatches(0, 'Обновите WebView2');
    $('find-close').focus({ preventScroll: true });
  }
}

function findStep(type) {
  if (!findTab || $('find-next').disabled) return;
  run('find_page', { tab: findTab, action: { type } });
}

function bindFind() {
  const field = $('find-query');
  field.addEventListener('input', () => {
    clearTimeout(findTimer);
    const revision = ++findRevision;
    const query = field.value;
    const tab = findTab;
    showFindMatches();
    if (!tab) return;
    if (!query) {
      run('find_page', { tab, action: { type: 'stop' } });
      return;
    }
    findTimer = setTimeout(async () => {
      const started = await run('find_page', { tab, action: { type: 'start', query, revision } });
      if (revision === findRevision && !started) showFindMatches(0, 'Поиск недоступен');
    }, 90);
  });
  field.addEventListener('keydown', e => {
    if (e.key === 'Enter' && e.shiftKey && !e.isComposing) {
      e.preventDefault();
      findStep('previous');
    }
  });
  findPanel().addEventListener('submit', e => {
    e.preventDefault();
    findStep('next');
  });
  $('find-previous').addEventListener('click', () => findStep('previous'));
  $('find-close').addEventListener('click', () => closeFind(true));
}
