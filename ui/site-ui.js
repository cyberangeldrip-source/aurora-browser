'use strict';

let activeSiteRequest;
let siteRequestRevision = 0;
let siteControlsRevision = 0;

function siteDialog() { return $('site-dialog'); }
function pageMenu() { return $('page-context'); }
function siteControls() { return $('site-controls'); }

function hideSiteRequest() {
  activeSiteRequest = undefined;
  pageMenu().hidden = true;
  if (siteDialog().open) siteDialog().close();
  $('site-dialog-input').value = '';
  setLayer();
}

function finishSiteRequest(action, extra = {}) {
  const request = activeSiteRequest;
  if (!request) return;
  ++siteRequestRevision;
  hideSiteRequest();
  run('resolve_site_request', { id: request.id, action, ...extra }).then(async () => {
    await refreshSiteRequest();
    if (!activeSiteRequest && request.tab === state.activeTabId && request.kind !== 'page_menu') {
      run('activate_tab', { id: request.tab });
    }
  });
}

function closePageMenu() {
  if (activeSiteRequest?.kind === 'page_menu') finishSiteRequest('cancel');
}

function menuLabel(value) {
  return value.replace(/&&|&/g, match => match === '&&' ? '&' : '');
}

function renderPageMenu(items, back) {
  const menu = pageMenu();
  const content = menu.firstElementChild;
  const nodes = document.createDocumentFragment();
  if (back) {
    const previous = button('Назад', 'back', '', back);
    previous.append('Назад');
    previous.setAttribute('role', 'menuitem');
    nodes.append(previous);
  }
  for (const item of items) {
    if (item.separator) {
      const line = document.createElement('hr');
      line.setAttribute('role', 'separator');
      nodes.append(line);
      continue;
    }
    const node = toText('button', '', menuLabel(item.label));
    node.type = 'button';
    node.setAttribute('role', 'menuitem');
    node.disabled = !item.enabled || (item.command === null && !item.children.length);
    if (item.checked) node.prepend(icon('check'));
    if (item.children.length) {
      node.setAttribute('aria-haspopup', 'menu');
      node.append(icon('forward'));
      node.addEventListener('click', () => renderPageMenu(item.children, () => renderPageMenu(items, back)));
    } else {
      node.addEventListener('click', () => finishSiteRequest('select', { command: item.command }));
    }
    nodes.append(node);
  }
  content.replaceChildren(nodes);
  content.scrollTop = 0;
  content.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
}

function positionPageMenu() {
  if (activeSiteRequest?.kind !== 'page_menu') return;
  const menu = pageMenu();
  const top = innerHeight <= chrome.offsetHeight ? activeSiteRequest.y
    : Math.max(8, Math.min(activeSiteRequest.y, innerHeight - 190));
  menu.style.setProperty('--menu-top', top + 'px');
  alignPopup(menu, activeSiteRequest.x);
}

function presentSiteDialog(request) {
  const dialog = siteDialog();
  const permission = request.kind === 'permission';
  const alert = request.dialog === 'alert';
  const leaving = request.dialog === 'beforeunload';
  const input = $('site-dialog-input');
  const message = $('site-dialog-message');
  $('site-dialog-title').textContent = permission ? request.label
    : leaving ? 'Покинуть страницу?' : alert ? 'Сообщение сайта' : 'Запрос сайта';
  $('site-dialog-origin').textContent = request.site;
  message.textContent = permission ? 'Сайт запрашивает разрешение.'
    : leaving ? 'Несохранённые изменения могут быть потеряны.' : request.message;
  message.hidden = !message.textContent;
  $('site-dialog-input-row').hidden = request.dialog !== 'prompt';
  input.value = request.dialog === 'prompt' ? request.initial : '';
  $('site-dialog-block').hidden = !permission || !request.persistent;
  $('site-dialog-once').hidden = !permission || !request.persistent;
  $('site-dialog-cancel').hidden = alert;
  $('site-dialog-cancel').textContent = leaving ? 'Остаться' : permission ? 'Не сейчас' : 'Отмена';
  $('site-dialog-accept').textContent = permission ? (request.persistent ? 'Разрешать' : 'Разрешить')
    : leaving ? 'Покинуть' : 'ОК';
  dialog.showModal();
  setLayer();
  run('focus_chrome').then(() => {
    if (!dialog.open || request.id !== activeSiteRequest?.id) return;
    const initial = request.dialog === 'prompt' ? input : alert ? $('site-dialog-accept') : $('site-dialog-cancel');
    initial.focus({ preventScroll: true });
    if (initial === input) input.select();
  });
}

async function refreshSiteRequest() {
  if (!isWindows || !state.activeTabId || !welcome.hidden) return;
  const revision = ++siteRequestRevision;
  let request;
  try { request = await core.invoke('site_request'); } catch { return; }
  if (revision !== siteRequestRevision || request?.tab && request.tab !== state.activeTabId) return;
  if (request?.id === activeSiteRequest?.id) return;
  if (activeSiteRequest) hideSiteRequest();
  if (!request || [confirmDialog, bookmarkEditor, groupEditor].some(dialog => dialog.open)) return;
  closeLayer();
  activeSiteRequest = request;
  if (request.kind !== 'page_menu') {
    presentSiteDialog(request);
    return;
  }
  pageMenu().hidden = false;
  positionPageMenu();
  renderPageMenu(request.items);
  setLayer();
  run('focus_chrome').then(() => {
    if (request.id === activeSiteRequest?.id) pageMenu().querySelector('button:not(:disabled)')?.focus();
  });
}

async function openSiteControls() {
  const controls = siteControls();
  const opening = controls.hidden;
  closeLayer();
  if (!opening) return;
  const anchor = $('site-icon');
  const status = $('site-controls-status');
  const rows = $('site-controls-list');
  const origin = $('site-controls-origin');
  const revision = ++siteControlsRevision;
  const tab = state.activeTabId;
  const url = state.currentUrl;
  rows.replaceChildren();
  origin.textContent = new URL(url).origin;
  status.textContent = 'Загрузка…';
  controls.hidden = false;
  alignPopup(controls, anchor.getBoundingClientRect().left);
  setLayer();
  $('site-controls-close').focus({ preventScroll: true });
  try {
    const result = await core.invoke('site_permissions');
    if (controls.hidden || revision !== siteControlsRevision || tab !== state.activeTabId || url !== state.currentUrl) return;
    status.textContent = result.private ? 'Выбор этого сайта в приватной вкладке действует только на текущий запрос.' : '';
    const options = [['ask', 'Спрашивать'], ['allow', 'Разрешать'], ['block', 'Блокировать']];
    for (const [kind, label, choice] of result.values) {
      if (choice === 'ask' && !['notifications', 'camera', 'microphone', 'location', 'clipboard', 'downloads'].includes(kind)) continue;
      const row = toText('label', 'site-control-row', label);
      const select = document.createElement('select');
      for (const [value, name] of options) select.add(new Option(name, value));
      select.value = choice;
      select.disabled = result.private;
      let saved = choice;
      select.addEventListener('change', async () => {
        select.disabled = true;
        try {
          await core.invoke('set_site_permission', { site: result.site, kind, choice: select.value });
          saved = select.value;
          status.textContent = 'Изменение сохранено';
        } catch (error) {
          select.value = saved;
          status.textContent = String(error);
        } finally {
          select.disabled = false;
        }
      });
      row.append(select);
      rows.append(row);
    }
  } catch (error) {
    if (revision === siteControlsRevision && !controls.hidden) status.textContent = String(error);
  }
}

function bindSiteUi() {
  const dialog = siteDialog();
  dialog.addEventListener('cancel', e => {
    e.preventDefault();
    finishSiteRequest('cancel');
  });
  dialog.querySelector('form').addEventListener('submit', e => {
    e.preventDefault();
    const request = activeSiteRequest;
    if (!request) return;
    finishSiteRequest(request.kind === 'permission' ? (request.persistent ? 'allow' : 'allow_once') : 'accept',
      { text: request.dialog === 'prompt' ? $('site-dialog-input').value : undefined });
  });
  $('site-dialog-block').addEventListener('click', () => finishSiteRequest('block'));
  $('site-dialog-once').addEventListener('click', () => finishSiteRequest('allow_once'));
  $('site-dialog-cancel').addEventListener('click', () => finishSiteRequest('cancel'));
  $('site-icon').addEventListener('click', openSiteControls);
  $('site-controls-close').addEventListener('click', dismissLayer);
  for (const element of [confirmDialog, bookmarkEditor, groupEditor]) element.addEventListener('close', refreshSiteRequest);
}
