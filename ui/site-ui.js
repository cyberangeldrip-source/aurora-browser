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
  $('site-icon').removeAttribute('data-request-anchor');
  $('site-dialog-input').value = '';
  $('site-dialog-user').value = '';
  $('site-dialog-password').value = '';
  setLayer();
}

function finishSiteRequest(action, extra = {}) {
  const request = activeSiteRequest;
  if (!request) return;
  ++siteRequestRevision;
  hideSiteRequest();
  run('resolve_site_request', { id: request.id, action, ...extra }).then(async () => {
    await refreshSiteRequest();
    if (!activeSiteRequest && request.tab === state.activeTabId && request.kind !== 'page_menu'
        && !(request.closing && action === 'accept')) {
      run('activate_tab', { id: request.tab });
    }
  });
}

function closePageMenu() {
  if (activeSiteRequest?.kind === 'page_menu') finishSiteRequest('cancel');
}

function repeatPageMenu(x, y) {
  const request = activeSiteRequest;
  if (request?.kind !== 'page_menu' || !request.page_background || pageMenu().hidden) return false;
  request.x = x;
  request.y = y;
  renderPageMenu(request.items);
  liquidGlass.replay(pageMenu());
  return true;
}

function menuLabel(value) {
  return value.replace(/&&|&/g, match => match === '&&' ? '&' : '');
}

const pageMenuIcons = Object.freeze({ back: 'back', forward: 'forward', reload: 'reload', copy: 'copy', cut: 'cut', paste: 'clipboard',
  saveAs: 'download', print: 'print', openLinkInNewTab: 'tabs', copyLinkLocation: 'link',
  saveImageAs: 'download', inspectElement: 'plugin', selectAll: 'edit' });

function renderPageMenu(items, back) {
  const menu = pageMenu();
  const content = menu.querySelector('.menu-items');
  const nodes = document.createDocumentFragment();
  const link = !back && activeSiteRequest?.link;
  nodes.append(contextHeading(link ? 'link' : 'globe', link ? 'Ссылка' : back ? 'Дополнительные действия' : 'Действия на странице'));
  if (link) {
    for (const [label, action] of [
      ['Открыть в новой вкладке', 'link_foreground'],
      ['Открыть в фоновой вкладке', 'link_background'],
    ]) {
      const item = contextItem(label, 'tabs', () => finishSiteRequest(action));
      if (action === 'link_foreground') item.classList.add('context-primary');
      nodes.append(item);
    }
  }
  if (back) {
    const previous = contextItem('Назад', 'back', back);
    previous.dataset.contextBack = '';
    nodes.append(previous);
  }
  for (const item of items) {
    if (item.separator) {
      const line = document.createElement('hr');
      line.setAttribute('role', 'separator');
      nodes.append(line);
      continue;
    }
    const glyph = item.checked ? 'check' : (Object.hasOwn(pageMenuIcons, item.name) ? pageMenuIcons[item.name] : 'menu');
    const node = contextItem(menuLabel(item.label), glyph, () => {
      if (item.children.length) renderPageMenu(item.children, () => renderPageMenu(items, back));
      else finishSiteRequest('select', { command: item.command });
    });
    node.disabled = !item.enabled || (item.command === null && !item.children.length);
    if (item.children.length) {
      node.setAttribute('aria-haspopup', 'menu');
      node.append(icon('forward'));
    }
    nodes.append(node);
  }
  content.replaceChildren(nodes);
  content.scrollTop = 0;
  positionPageMenu();
  content.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
}

function positionPageMenu() {
  if (activeSiteRequest?.kind !== 'page_menu') return;
  const menu = pageMenu();
  const desiredHeight = Math.min(menu.querySelector('.menu-items').scrollHeight + 2, innerHeight - 16);
  const top = innerHeight <= chrome.offsetHeight ? activeSiteRequest.y
    : Math.max(8, Math.min(activeSiteRequest.y, innerHeight - desiredHeight - 8));
  menu.style.setProperty('--menu-top', top + 'px');
  alignPopup(menu, activeSiteRequest.x);
}

async function focusSiteSurface(request) {
  // setLayer queues the overlay resize. Wait for the host to show its WebView before focusing.
  await Promise.resolve();
  await syncOverlay();
  if (request.id !== activeSiteRequest?.id) return false;
  await run('focus_chrome');
  return request.id === activeSiteRequest?.id;
}

function positionSiteDialog() {
  const dialog = siteDialog();
  if (!dialog.open) return;
  const edge = 12;
  const placement = dialog.dataset.placement;
  const anchor = placement === 'site' ? $('site-icon') : null;
  const bounds = anchor?.getBoundingClientRect();
  const width = dialog.offsetWidth;
  const toolbar = chrome.getBoundingClientRect();
  let left = (innerWidth - width) / 2;
  let top = toolbar.height ? toolbar.bottom + edge : edge;
  if (placement === 'site') {
    left = bounds?.width ? bounds.left - 4 : edge;
  }
  if (bounds?.height) top = bounds.bottom + 8;
  left = Math.max(edge, Math.min(left, innerWidth - width - edge));
  dialog.style.setProperty('--request-left', Math.round(left) + 'px');
  dialog.style.setProperty('--request-top', Math.round(top) + 'px');
}

function presentSiteDialog(request) {
  const dialog = siteDialog();
  const permission = request.kind === 'permission';
  const external = request.kind === 'external';
  const authentication = request.kind === 'authentication';
  const alert = request.dialog === 'alert';
  const leaving = request.dialog === 'beforeunload';
  const closing = leaving && request.closing;
  const input = $('site-dialog-input');
  const message = $('site-dialog-message');
  dialog.dataset.placement = permission || external || authentication ? 'site' : 'page';
  if (dialog.dataset.placement === 'site') $('site-icon').setAttribute('data-request-anchor', '');
  $('site-dialog-icon').replaceChildren(icon(external ? 'external' : permission || authentication ? 'shield' : 'globe'));
  $('site-dialog-title').textContent = authentication ? 'Вход на сайт' : external ? 'Открыть приложение?' : permission ? request.label
    : closing ? 'Закрыть вкладку?' : leaving ? 'Покинуть страницу?' : alert ? 'Сообщение сайта' : 'Запрос сайта';
  $('site-dialog-origin').textContent = request.site;
  message.textContent = authentication ? (request.encrypted ? 'Сайт запрашивает имя пользователя и пароль.'
    : 'Данные будут переданы по незашифрованному соединению.') : external ? request.application : permission ? 'Сайт запрашивает разрешение.'
    : leaving ? 'Несохранённые изменения могут быть потеряны.' : request.message;
  message.hidden = !message.textContent;
  $('site-dialog-input-row').hidden = request.dialog !== 'prompt';
  $('site-dialog-user-row').hidden = !authentication;
  $('site-dialog-password-row').hidden = !authentication;
  input.value = request.dialog === 'prompt' ? request.initial : '';
  $('site-dialog-block').hidden = !permission || !request.persistent;
  $('site-dialog-once').hidden = !permission || !request.persistent;
  $('site-dialog-cancel').hidden = alert;
  $('site-dialog-cancel').textContent = leaving ? 'Остаться' : permission ? 'Не сейчас' : 'Отмена';
  $('site-dialog-accept').textContent = authentication ? 'Войти' : external ? 'Открыть' : permission ? (request.persistent ? 'Разрешать' : 'Разрешить')
    : closing ? 'Закрыть вкладку' : leaving ? 'Покинуть' : 'ОК';
  dialog.showModal();
  positionSiteDialog();
  setLayer();
  focusSiteSurface(request).then(focused => {
    if (!dialog.open || !focused) return;
    const initial = authentication && request.encrypted ? $('site-dialog-user')
      : request.dialog === 'prompt' ? input : alert ? $('site-dialog-accept') : $('site-dialog-cancel');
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
  renderPageMenu(request.items);
  setLayer();
  focusSiteSurface(request).then(focused => {
    if (focused) pageMenu().querySelector('button:not(:disabled)')?.focus();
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
  const protection = $('site-protection-mode');
  $('site-protection-row').hidden = !state.protectionSite || state.private;
  const globalProtectionOff = state.settings?.protection_mode === 'off';
  protection.value = globalProtectionOff ? 'off' : state.protectionSite?.[1] ?? '';
  protection.disabled = globalProtectionOff;
  protection.title = globalProtectionOff ? 'Защита выключена в общих настройках' : '';
  protection.onchange = async () => {
    const previous = state.protectionSite?.[1] ?? '';
    protection.disabled = true;
    try {
      await core.invoke('set_site_protection', { id: tab, address: url, mode: protection.value || null });
      if (revision === siteControlsRevision) status.textContent = 'Уровень сохранён. Обновите страницу для применения.';
    } catch (error) {
      if (revision === siteControlsRevision) {
        protection.value = previous;
        status.textContent = String(error);
      }
    } finally {
      if (revision === siteControlsRevision) protection.disabled = state.settings?.protection_mode === 'off';
    }
  };
  rows.replaceChildren();
  $('site-logins-button').hidden = !isWindows || state.private || !url.startsWith('https://');
  $('site-logins-button').setAttribute('aria-expanded', 'false');
  $('site-logins').hidden = true;
  $('site-login-accounts').replaceChildren();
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
      const row = toText('label', 'site-control-row', '');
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
      row.append(toText('span', '', label), select);
      rows.append(row);
    }
  } catch (error) {
    if (revision === siteControlsRevision && !controls.hidden) status.textContent = String(error);
  }
}

async function toggleSiteLogins() {
  const list = $('site-logins');
  const trigger = $('site-logins-button');
  const status = $('site-logins-status');
  list.hidden = !list.hidden;
  trigger.setAttribute('aria-expanded', String(!list.hidden));
  if (list.hidden) return;
  const tab = state.activeTabId;
  const url = state.currentUrl;
  const revision = siteControlsRevision;
  const accounts = $('site-login-accounts');
  accounts.replaceChildren();
  status.textContent = 'Проверяем сохранённые входы…';
  const result = await run('password_accounts');
  if (siteControls().hidden || list.hidden || revision !== siteControlsRevision
      || tab !== state.activeTabId || url !== state.currentUrl) return;
  if (!Array.isArray(result)) {
    status.textContent = 'Не удалось прочитать сохранённые входы.';
    return;
  }
  status.textContent = result.length ? '' : 'Для этого сайта нет сохранённых входов.';
  renderLoginAccounts(accounts, result, tab, url);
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
    if (request.kind === 'authentication') {
      finishSiteRequest('accept', { credentials: {
        username: $('site-dialog-user').value,
        password: $('site-dialog-password').value,
      } });
      return;
    }
    finishSiteRequest(request.kind === 'permission' ? (request.persistent ? 'allow' : 'allow_once') : 'accept',
      { text: request.dialog === 'prompt' ? $('site-dialog-input').value : undefined });
  });
  $('site-dialog-block').addEventListener('click', () => finishSiteRequest('block'));
  $('site-dialog-once').addEventListener('click', () => finishSiteRequest('allow_once'));
  $('site-dialog-cancel').addEventListener('click', () => finishSiteRequest('cancel'));
  $('site-icon').addEventListener('click', openSiteControls);
  $('site-controls-close').addEventListener('click', dismissLayer);
  $('site-logins-button').addEventListener('click', toggleSiteLogins);
  $('site-data-clear').addEventListener('click', async () => {
    const site = $('site-controls-origin').textContent;
    if (!site || !await confirmAction('Очистить данные сайта?', site + ' · Будут удалены cookies и локальные данные. На сайте может потребоваться войти снова.', 'Очистить', 'danger')) return;
    if (await run('clear_current_site_data', { site })) toast('Данные сайта очищены. Обновите страницу.');
  });
  for (const element of [confirmDialog, bookmarkEditor, groupEditor]) element.addEventListener('close', refreshSiteRequest);
}
