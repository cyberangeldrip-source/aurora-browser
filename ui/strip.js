'use strict';

const { core, event } = window.__TAURI__ ?? {};
const $ = (id) => document.getElementById(id);
const root = document.documentElement;
if (window.__AURORA_NATIVE_DRAG_EDGE__) $('window-drag-edge').hidden = true;
const address = $('address');
const chrome = $('chrome');
const welcome = $('welcome');
const menu = $('menu');
const tabContext = $('tab-context');
const tabBarContext = $('tab-bar-context');
const bookmarkBarContext = $('bookmark-bar-context');
const barContexts = [tabContext, tabBarContext, bookmarkBarContext];
const addressContext = $('address-context');
const panel = $('panel-overlay');
const bookmarkMenu = $('bookmark-menu');
let bookmarkAnchor;
const downloads = $('downloads');
const extensions = $('extensions');
const updatePanel = $('update-panel');
const suggest = $('suggest');
const suggestions = $('suggest-items');
const settingsPanel = panel.querySelector('.panel');
const backdrop = $('overlay-backdrop');
const confirmDialog = $('confirm');
const bookmarkEditor = $('bookmark-editor');
const groupEditor = $('tab-group-editor');

const svgNamespace = 'http://www.w3.org/2000/svg';
function icon(name) {
  const svg = document.createElementNS(svgNamespace, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('stroke-width', '2');
  svg.setAttribute('aria-hidden', 'true');
  const glyph = document.createElementNS(svgNamespace, 'use');
  glyph.setAttribute('href', 'glyphs.svg#' + name);
  svg.append(glyph);
  return svg;
}
for (const node of document.querySelectorAll('[data-icon]')) node.prepend(icon(node.dataset.icon));

const isWindows = /Windows/.test(navigator.userAgent);
let state = { settings: null, tabs: [], bookmarks: [], zoom: 1 };
let settingsDraft;
let settingsQueue = Promise.resolve();
let latestSave = 0;
let currentPanel = '';
let panelReturnFocus;
let editorId;
let selectedSuggestion = -1;
let suggestionRows = [];
let suggestionRequest = 0;
let suggestionTimer;
let toastTimer;
let currentOverlay = 0;
let sentOverlay = 0;
let overlayPending = false;
let viewportRevision = 0;
let layerQueued = false;
let layerRevision = 0;
let layerTimer;
let glassIntent;
let contextTabId;
let tabContextAnchor;
let addressEdit;
let syncPending = false;
let syncAgain = false;
let fileExportUrl;
let tabSignature = '';
let tabsRendered = false;
let bookmarkTheme;
let editAddress = false;
let appliedSettings;

function toast(message) {
  const node = $('toast');
  node.textContent = typeof message === 'string' ? message : String(message?.message ?? message);
  node.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { node.hidden = true; }, 3200);
}
async function run(command, args) {
  try {
    const result = await core.invoke(command, args);
    return result === null || result === undefined ? true : result;
  } catch (error) {
    toast(error);
    return null;
  }
}
function internalPath(raw) {
  try {
    const url = new URL(raw);
    if (url.protocol === 'aurora:') return url.host === 'app' ? url.pathname.slice(1) : url.host;
    if (url.origin === 'http://aurora.localhost') return url.pathname.slice(1);
  } catch {}
  return null;
}
function displayUrl(raw) {
  const path = internalPath(raw);
  return path === null ? raw : !path || path === 'home' || path === 'private' ? '' : 'aurora://' + path;
}
function favicon(url, title, tab, bookmark) {
  const box = document.createElement('span');
  box.className = 'favicon';
  box.setAttribute('aria-hidden', 'true');
  if (internalPath(url) !== null) {
    const img = new Image(16, 16);
    img.alt = '';
    img.src = 'aurora-mark.svg';
    box.append(img);
  } else if (tab || bookmark) {
    const img = new Image(16, 16);
    img.alt = '';
    img.decoding = 'async';
    if (tab && tab.id !== state.activeTabId) img.loading = 'lazy';
    const origin = isWindows ? 'http://aurora.localhost' : 'aurora://app';
    img.addEventListener('error', () => box.replaceChildren(icon('globe')), { once: true });
    img.src = tab ? origin + '/res/tab-icon/' + tab.id + '?v=' + (tab.faviconRevision ?? 0) + '&theme=' + root.dataset.theme
      : origin + '/res/favorite/' + bookmark.id + '?theme=' + root.dataset.theme;
    box.append(img);
  } else {
    const key = (() => { try { return new URL(url).host; } catch { return url; } })();
    let hash = 5381;
    for (const char of key) hash = ((hash * 33) + char.codePointAt(0)) >>> 0;
    box.style.setProperty('--hue', hash % 360);
    box.textContent = (Array.from(title.trim())[0] || '•').toUpperCase();
  }
  return box;
}
function button(label, glyph, className, click) {
  const item = document.createElement('button');
  item.type = 'button';
  item.title = label;
  item.setAttribute('aria-label', label);
  item.className = className;
  item.append(icon(glyph));
  item.addEventListener('click', click);
  return item;
}
function toText(tag, className, value) {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = value;
  return node;
}

function showPageProblem(next) {
  const problem = $('page-problem');
  const titles = {
    dns: 'Не удалось найти сайт',
    offline: 'Нет соединения с сетью',
    timeout: 'Сайт слишком долго отвечает',
    connection: 'Не удалось подключиться к сайту',
    engine: 'Страница остановилась',
    unresponsive: 'Страница не отвечает',
  };
  const title = titles[next.problem];
  if (title) {
    $('page-problem-title').textContent = title;
    $('page-problem-address').textContent = displayUrl(next.currentUrl ?? '');
    $('page-problem-back').hidden = !next.canBack;
  }
  if (problem.hidden === Boolean(title)) {
    problem.hidden = !title;
    setLayer();
  }
}

function showState(next) {
  const extensionScopeChanged = state.private !== next.private || JSON.stringify(state.settings?.pinned_extensions) !== JSON.stringify(next.settings?.pinned_extensions);
  const tabChanged = state.activeTabId !== next.activeTabId;
  const bookmarksChanged = JSON.stringify(state.bookmarks) !== JSON.stringify(next.bookmarks);
  const recentChanged = JSON.stringify(state.recentlyClosed) !== JSON.stringify(next.recentlyClosed);
  const pageChanged = tabChanged || state.currentUrl !== next.currentUrl;
  const fullscreenChanged = Boolean(state.mediaFullscreen) !== Boolean(next.mediaFullscreen);
  state = next;
  if (tabChanged && !panel.hidden) closeLayer();
  if (extensionScopeChanged) document.dispatchEvent(new Event('aurora-pinned-extensions'));
  updateReloadFrame(next);
  if (pageChanged || fullscreenChanged || (hoveredTab && !next.tabs.some(tab =>
    String(tab.id) === hoveredTab.dataset.id && tab.url === previewedAddress))) closeTabPreview();
  if (fullscreenChanged) {
    root.classList.toggle('media-fullscreen', next.mediaFullscreen);
    if (next.mediaFullscreen && !activeSiteRequest) closeLayer();
    positionPageMenu();
    liquidGlass.setPage(glassPage().key);
  }
  showPageProblem(next);
  if (pageChanged) {
    closeFind();
    liquidGlass.setPage(glassPage().key);
    if (currentOverlay) setLayer();
  }
  if (tabChanged || !editAddress) address.value = displayUrl(next.currentUrl);
  const site = $('site-icon');
  const internal = internalPath(next.currentUrl) !== null;
  const secure = next.currentUrl.startsWith('https:') && !next.failed;
  const siteSymbol = next.failed ? 'alert' : next.private ? 'private' : internal ? 'search' : secure ? 'lock' : 'globe';
  if (site.dataset.icon !== siteSymbol) {
    site.dataset.icon = siteSymbol;
    site.replaceChildren(icon(siteSymbol));
  }
  site.classList.toggle('failed', next.failed);
  site.disabled = !isWindows || internal || !/^https?:\/\//i.test(next.currentUrl);
  site.title = next.problem === 'tls' ? 'Проблема с сертификатом сайта'
    : site.disabled ? (internal ? 'Страница Aurora' : 'Адрес сайта') : 'Данные и разрешения сайта';

  $('progress').hidden = !next.loading;
  const reload = $('reload');
  const reloadAction = next.loading ? 'stop' : 'reload';
  if (reload.dataset.action !== reloadAction) {
    reload.dataset.action = reloadAction;
    reload.title = next.loading ? 'Остановить загрузку' : 'Обновить (Ctrl+R)';
    reload.replaceChildren(icon(next.loading ? 'close' : 'reload'));
  }
  $('back').disabled = isWindows && !next.canBack;
  $('forward').disabled = isWindows && !next.canForward;
  $('bookmark').disabled = !next.canBookmark;
  $('bookmark').setAttribute('aria-pressed', String(next.bookmarked));
  $('bookmark').title = next.bookmarked ? 'Убрать из закладок (Ctrl+D)' : 'Добавить в закладки (Ctrl+D)';
  $('zoom-label').textContent = Math.round(next.zoom * 100) + '%';
  for (const item of document.querySelectorAll('[data-command="reopen"]')) item.disabled = !next.canReopen;

  if (!settingsDraft) applySettings(next.settings);
  const nextSignature = JSON.stringify([next.activeTabId, root.dataset.theme, next.tabs]);
  const tabsChanged = tabSignature !== nextSignature;
  if (tabsChanged) {
    tabSignature = nextSignature;
    renderTabs();
  }
  if (currentPanel === 'tabs' && (tabsChanged || recentChanged)) renderTabList();
  if (bookmarksChanged || bookmarkTheme !== root.dataset.theme) {
    if (currentPanel === 'bookmarks') renderBookmarks();
    renderBookmarkStrip();
  }
  if (currentPanel === 'bookmarks') updateBookmarkAdd();
  if (contextTabId && !next.tabs.some(tab => tab.id === contextTabId)) dismissLayer();
  if (pageChanged) {
    if (!siteControls().hidden) closeLayer();
    refreshSiteRequest();
  }
  if (pageChanged && currentOverlay) setLayer();
  if (pageChanged && currentPanel === 'transfer') refreshPasswordAccounts();
  if (pageChanged && currentPanel === 'plugins') $('plugin-use-site').hidden = !currentPluginHost();
  if (tabChanged && !downloads.hidden) {
    $('download-rows').replaceChildren();
    refreshDownloads();
  }
}

function scheduleSync() {
  if (syncPending) {
    syncAgain = true;
    return;
  }
  syncPending = true;
  requestAnimationFrame(async () => {
    const value = await run('ui_state');
    if (value) showState(value);
    syncPending = false;
    if (syncAgain) {
      syncAgain = false;
      scheduleSync();
    }
  });
}
async function resync() {
  const value = await run('ui_state');
  if (value) showState(value);
}

function renderTabs() {
  const list = $('tabs');
  const incoming = [];
  const known = new Map(Array.from(list.children, (node) => [node.dataset.groupKey ?? node.dataset.id, node]));
  const animate = tabsRendered && liquidGlass.animated() && !tabDrag?.moving && !finishTabSettle;
  const previous = new Map();
  const layoutChanged = () => state.tabs.some(tab => {
    const node = known.get(String(tab.id));
    const hidden = Boolean(tab.group?.collapsed) && tab.id !== state.activeTabId;
    return !node || node.hidden !== hidden || node.classList.contains('pinned-tab') !== Boolean(tab.pinned);
  });
  if (animate && (list.querySelectorAll('.tab').length !== state.tabs.length || layoutChanged())) {
    const left = tabStrip.scrollLeft;
    const right = left + tabStrip.clientWidth;
    for (const node of known.values()) {
      if (!node.hidden && node.offsetLeft < right && node.offsetLeft + node.offsetWidth > left) {
        previous.set(node, node.offsetLeft - left);
      }
    }
  }
  const groups = new Set();
  let index = 0;
  let visible = 0;
  let pinned = 0;
  for (const tab of state.tabs) {
    if (tab.group) {
      const key = (tab.private ? 'private:' : 'group:') + tab.group.id;
      if (!groups.has(key)) {
        const chip = known.get(key) ?? makeGroupChip(key);
        known.delete(key);
        groups.add(key);
        const name = tab.group.name || 'Группа';
        chip.lastElementChild.textContent = name;
        chip.dataset.tabId = tab.id;
        chip.title = (tab.group.collapsed ? 'Развернуть' : 'Свернуть') + ' · ' + name;
        chip.setAttribute('aria-label', chip.title);
        chip.setAttribute('aria-expanded', String(!tab.group.collapsed));
        chip.style.setProperty('--group-hue', groupHue(tab.group.color));
        if (list.children[index] !== chip) list.insertBefore(chip, list.children[index] ?? null);
        index++;
      }
    }
    let row = known.get(String(tab.id));
    const active = tab.id === state.activeTabId;
    if (!row) {
      row = document.createElement('div');
      row.className = 'tab';
      row.dataset.id = tab.id;
      const select = document.createElement('button');
      select.className = 'tab-select';
      select.type = 'button';
      select.setAttribute('role', 'tab');
      select.setAttribute('aria-keyshortcuts', 'Alt+Shift+ArrowLeft Alt+Shift+ArrowRight');
      select.addEventListener('click', () => selectTab(tab.id));
      row.append(select, button('Закрыть вкладку', 'close', 'tab-close', () => closeTab(tab.id)));
      incoming.push(row);
    }
    known.delete(String(tab.id));
    const hidden = Boolean(tab.group?.collapsed) && !active;
    if (row.hidden !== hidden) row.hidden = hidden;
    if (!row.hidden) visible++;
    if (tab.pinned) pinned++;
    row.classList.toggle('active', active);
    row.classList.toggle('private', Boolean(tab.private));
    row.classList.toggle('pinned-tab', Boolean(tab.pinned));
    row.classList.toggle('muted-tab', Boolean(tab.muted));
    const select = row.firstElementChild;
    const title = [tab.pinned ? 'Закреплена' : tab.group?.name, tab.muted ? 'Без звука' : '', tab.title].filter(Boolean).join(' · ');
    if (select.getAttribute('aria-label') !== title) {
      select.title = title;
      select.setAttribute('aria-label', title);
    }
    row.classList.toggle('grouped-tab', Boolean(tab.group));
    if (tab.group) row.style.setProperty('--group-hue', groupHue(tab.group.color));
    else row.style.removeProperty('--group-hue');
    const selected = String(active);
    if (select.getAttribute('aria-selected') !== selected) select.setAttribute('aria-selected', selected);
    const site = internalPath(tab.url) !== null ? 'internal' : 'web';
    const glyphKey = [site, tab.faviconRevision ?? 0, root.dataset.theme, Boolean(tab.private)].join(':');
    if (row.dataset.glyph !== glyphKey) {
      row.dataset.glyph = glyphKey;
      const glyph = tab.private && site === 'internal' ? icon('private') : favicon(tab.url, tab.title, tab);
      const sound = toText('span', 'tab-muted-glyph', '');
      sound.append(icon('muted'));
      select.replaceChildren(glyph, toText('span', 'tab-title', tab.title), sound);
    } else if (select.children[1].textContent !== tab.title) {
      select.children[1].textContent = tab.title;
    }
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] ?? null);
    index++;
  }
  for (const node of known.values()) node.remove();
  tabStrip.style.setProperty('--tab-count', visible - pinned);
  tabStrip.style.setProperty('--pinned-count', pinned);
  tabStrip.style.setProperty('--group-count', groups.size);
  if (!tabDrag?.moving && !finishTabSettle) revealTab(list.querySelector('.tab.active'));
  if (animate) {
    for (const [node, x] of previous) {
      if (!node.isConnected || node.hidden) continue;
      const shift = x - node.offsetLeft + tabStrip.scrollLeft;
      if (Math.abs(shift) < 1 || Math.abs(shift) > 240) continue;
      node.animate([{ translate: shift + 'px' }, { translate: 'none' }], {
        duration: 245, easing: 'cubic-bezier(.2,.82,.22,1)',
      });
    }
    for (const row of incoming.filter(row => !row.hidden)) {
      row.animate([{ opacity: 0, translate: '0 4px' }, { opacity: 1, translate: 'none' }], {
        duration: 185, easing: 'cubic-bezier(.18,.82,.24,1)',
      });
    }
  }
  tabsRendered = true;
}

function groupHue(color) {
  return [220,208,358,42,146,330,271,27,181][color] ?? 220;
}
function makeGroupChip(key) {
  const chip = button('Группа вкладок', 'down', 'tab-group', async () => {
    if (await run('toggle_tab_group', { id: Number(chip.dataset.tabId) })) await resync();
  });
  chip.dataset.groupKey = key;
  chip.append(toText('span', '', ''));
  return chip;
}

const tabStrip = $('tabs-scroll');
const tabList = $('tabs');
const tabPreview = $('tab-preview');
const tabPreviewImage = $('tab-preview-image');
let hoveredTab;
let previewedAddress;
let previewTimer;
let previewRevision = 0;
let previewCapture = false;

function closeTabPreview() {
  clearTimeout(previewTimer);
  ++previewRevision;
  hoveredTab = undefined;
  previewedAddress = undefined;
  if (tabPreview.hidden) return;
  tabPreview.hidden = true;
  tabPreviewImage.hidden = true;
  tabPreviewImage.removeAttribute('src');
  setLayer();
}

tabList.addEventListener('pointerover', e => {
  const row = e.target.closest?.('.tab');
  if (row === hoveredTab) return;
  closeTabPreview();
  if (!row || e.buttons || e.pointerType === 'touch' || !root.classList.contains('tab-previews')) return;
  const tab = state.tabs.find(item => String(item.id) === row.dataset.id);
  if (!tab) return;
  hoveredTab = row;
  previewedAddress = tab.url;
  const revision = previewRevision;
  previewTimer = setTimeout(async () => {
    if (!row.isConnected || revision !== previewRevision || currentOverlay || !welcome.hidden) return;
    $('tab-preview-icon').replaceChildren(favicon(tab.url, tab.title, tab));
    $('tab-preview-title').textContent = tab.title;
    let domain;
    try { domain = new URL(tab.url).hostname; } catch {}
    $('tab-preview-site').textContent = tab.private ? 'Приватная вкладка' : internalPath(tab.url) !== null ? 'Aurora' : domain || 'Локальная страница';
    const placeholder = $('tab-preview-placeholder');
    const capture = isWindows && !tab.private && !previewCapture;
    placeholder.textContent = tab.private ? 'Приватный просмотр'
      : capture ? 'Загрузка предпросмотра…' : 'Предпросмотр недоступен';
    tabPreview.toggleAttribute('data-private', Boolean(tab.private));
    tabPreview.hidden = false;
    const anchor = row.getBoundingClientRect();
    alignPopup(tabPreview, anchor.left + (anchor.width - tabPreview.offsetWidth) / 2);
    setLayer();
    if (!capture) return;
    previewCapture = true;
    try {
      const sample = await core.invoke('tab_preview', { id: tab.id });
      if (!sample || revision !== previewRevision || tabPreview.hidden) return;
      const source = 'data:image/jpeg;base64,' + sample;
      tabPreviewImage.src = source;
      await tabPreviewImage.decode();
      if (revision !== previewRevision || tabPreview.hidden || tabPreviewImage.src !== source) return;
      tabPreviewImage.hidden = false;
      if (liquidGlass.animated()) tabPreviewImage.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 135 });
    } catch {} finally {
      previewCapture = false;
      if (revision === previewRevision && tabPreviewImage.hidden) placeholder.textContent = 'Предпросмотр недоступен';
    }
  }, 460);
});
tabList.addEventListener('pointerout', e => {
  if (hoveredTab && (!(e.relatedTarget instanceof Node) || !hoveredTab.contains(e.relatedTarget))) closeTabPreview();
});
tabStrip.addEventListener('scroll', closeTabPreview, { passive: true });
document.addEventListener('pointerdown', closeTabPreview, true);
document.addEventListener('keydown', closeTabPreview, true);
window.addEventListener('blur', closeTabPreview);

let tabDrag;
let suppressTabClickUntil = 0;
let finishTabSettle;

function contextItem(label, glyph, click, danger = false) {
  const node = button(label, glyph, danger ? 'context-action context-danger' : 'context-action', click);
  node.setAttribute('role', 'menuitem');
  node.append(toText('span', '', label));
  return node;
}

function contextHeading(glyph, label, detail = '') {
  const heading = toText('div', 'context-heading', '');
  const title = toText('div', '', '');
  title.append(toText('strong', '', label));
  if (detail) title.append(toText('span', '', detail));
  heading.append(icon(glyph), title);
  heading.setAttribute('aria-hidden', 'true');
  return heading;
}

function presentBarContext(popup, items, x, anchor) {
  tabContextAnchor = anchor;
  if (popup === tabBarContext) items.unshift(contextHeading('tabs', 'Панель вкладок'));
  if (popup === bookmarkBarContext) items.unshift(contextHeading('star', 'Панель закладок'));
  popup.querySelector('.menu-items').replaceChildren(...items);
  popup.hidden = false;
  alignPopup(popup, x ?? anchor.getBoundingClientRect().left + 12);
  setLayer();
  popup.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
}

function openTabContext(row, pointerX, groupMenu = false) {
  const id = Number(groupMenu ? row.dataset.tabId : row.dataset.id);
  const tab = state.tabs.find(item => item.id === id);
  if (!tab) return;
  closeLayer();
  contextTabId = id;
  const anchor = groupMenu ? row : row.querySelector('.tab-select');
  const items = [contextHeading(groupMenu ? 'group' : 'tabs', groupMenu ? 'Группа вкладок' : 'Вкладка', groupMenu ? tab.group?.name : tab.title)];
  const item = (label, glyph, action, danger) => items.push(contextItem(label, glyph, action, danger));
  const native = action => () => {
    dismissLayer();
    return run('tab_context_action', { id, action });
  };
  const groupAction = action => () => {
    closeLayer();
    return run('edit_tab_group', { id, edit: { action } });
  };
  const editGroup = () => {
    const anchor = tabContextAnchor;
    closeLayer();
    openGroupEditor(tab, anchor);
  };
  if (groupMenu && tab.group) {
    item('Название группы', 'edit', editGroup);
    item('Новая вкладка в группе', 'plus', native('new_in_group'));
    item(tab.group.collapsed ? 'Развернуть группу' : 'Свернуть группу', 'down', () => {
      dismissLayer();
      run('toggle_tab_group', { id });
    });
    items.push(document.createElement('hr'));
    item('Разгруппировать вкладки', 'group', groupAction('ungroup'));
    item('Закрыть группу', 'close-group', native('close_group'), true);
  } else {
    if (id !== state.activeTabId) item('Перейти к вкладке', 'arrow', () => { closeLayer(); selectTab(id); });
    item('Обновить', 'reload', native('reload'));
    item('Дублировать', 'restore', () => {
      closeLayer();
      run('add_tab', { url: tab.url, private: Boolean(tab.private) });
    });
    if (displayUrl(tab.url)) item('Копировать адрес', 'link', async () => {
      dismissLayer();
      try {
        await navigator.clipboard.writeText(displayUrl(tab.url));
        toast('Адрес скопирован');
      } catch {
        toast('Не удалось скопировать адрес');
      }
    });
    items.push(document.createElement('hr'));
    item(tab.pinned ? 'Открепить вкладку' : 'Закрепить вкладку', 'pin', native(tab.pinned ? 'unpin' : 'pin'));
    if (isWindows) item(tab.muted ? 'Включить звук' : 'Выключить звук', tab.muted ? 'speaker' : 'muted', native(tab.muted ? 'unmute' : 'mute'));
    if (!tab.pinned) item('Группа вкладок…', 'group', editGroup);
    if (tab.group) item('Убрать из группы', 'minus', groupAction('remove'));
    items.push(document.createElement('hr'));
    item('Закрыть вкладку', 'close', () => { closeLayer(); closeTab(id); }, true);
    if (state.tabs.some(other => other.id !== id && !other.pinned)) item('Закрыть другие вкладки', 'close-others', native('close_others'));
    if (state.tabs.slice(state.tabs.indexOf(tab) + 1).some(other => !other.pinned)) item('Закрыть вкладки справа', 'close-right', native('close_right'));
  }
  tabContext.setAttribute('aria-label', groupMenu && tab.group ? 'Действия с группой вкладок' : 'Действия с вкладкой');
  presentBarContext(tabContext, items, pointerX, anchor);
}

tabList.addEventListener('contextmenu', e => {
  const row = e.target.closest('.tab, .tab-group');
  if (!row) return;
  e.preventDefault();
  finishTabSettle?.();
  openTabContext(row, e.clientX || undefined, row.classList.contains('tab-group'));
});

document.addEventListener('contextmenu', e => {
  if (e.defaultPrevented) return;
  e.preventDefault();
  if (!(e.target instanceof Element)) return;
  if (e.target === backdrop) {
    if (!repeatPageMenu(e.clientX, e.clientY)) dismissLayer();
    return;
  }
  const bookmarks = e.target.closest('#bookmark-bar');
  const tabs = e.target.closest('#tabs-row, #toolbar');
  if (!bookmarks && !tabs) return;
  if (e.target.closest('button, input, textarea, select')) return;
  closeLayer();
  const item = (label, glyph, action, disabled = false) => {
    const node = contextItem(label, glyph, () => {
      dismissLayer();
      action();
    });
    node.disabled = disabled;
    return node;
  };
  if (bookmarks) {
    presentBarContext(bookmarkBarContext, [
      item('Все закладки', 'star', () => openPanel('bookmarks')),
      item(state.bookmarked ? 'Убрать текущую страницу' : 'Добавить текущую страницу',
        'star', toggleBookmark, !state.canBookmark),
      item('Скрыть панель закладок', 'close', () => changeSetting('show_bookmark_bar', false, true)),
    ], e.clientX || undefined, $('bookmark-library'));
  } else {
    tabBarContext.classList.toggle('toolbar-context', tabs.id === 'toolbar');
    presentBarContext(tabBarContext, [
      item('Новая вкладка', 'plus', () => newTab()),
      item('Приватная вкладка', 'private', () => newTab(true)),
      item('Восстановить вкладку', 'restore', () => run('reopen_tab', { id: null }), !state.canReopen),
      item('Все вкладки', 'tabs', () => openPanel('tabs')),
    ], e.clientX || undefined, tabs.id === 'toolbar' ? $('menu-button') : $('newtab'));
  }
});

for (const popup of [...barContexts, addressContext, pageMenu(), bookmarkMenu, menu]) {
  popup.addEventListener('keydown', e => {
    if (popup === pageMenu() && ['ArrowRight', 'ArrowLeft'].includes(e.key)) {
      const item = e.key === 'ArrowRight' ? document.activeElement?.closest('[aria-haspopup="menu"]')
        : popup.querySelector('[data-context-back]');
      if (item && !item.disabled) { e.preventDefault(); item.click(); }
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const items = [...popup.querySelectorAll('button:not(:disabled)')].filter(item => item.getClientRects().length);
    if (!items.length) return;
    e.preventDefault();
    const index = items.indexOf(document.activeElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 :
      index < 0 ? (e.key === 'ArrowDown' ? 0 : items.length - 1) :
        (index + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
    items[next].focus();
  });
}

function revealTab(tab) {
  if (!tab || tabStrip.clientWidth === 0) return;
  // Animated transforms must not shrink the area we scroll into view.
  const left = tab.offsetLeft;
  const right = left + tab.offsetWidth;
  const visibleLeft = tabStrip.scrollLeft;
  const visibleRight = visibleLeft + tabStrip.clientWidth;
  if (left < visibleLeft) tabStrip.scrollLeft = left - 2;
  else if (right > visibleRight) tabStrip.scrollLeft = right - tabStrip.clientWidth + 2;
}

for (const track of [tabStrip, $('bookmark-strip'), $('pinned-extensions'), panel.querySelector('.panel-sidebar')]) {
  track.addEventListener('wheel', e => {
    if (e.ctrlKey || track.scrollWidth <= track.clientWidth || Math.abs(e.deltaY) <= Math.abs(e.deltaX)) return;
    e.preventDefault();
    const unit = e.deltaMode === WheelEvent.DOM_DELTA_LINE ? 32 :
      e.deltaMode === WheelEvent.DOM_DELTA_PAGE ? track.clientWidth : 1;
    track.scrollLeft += e.deltaY * unit;
  }, { passive: false });
}
tabList.addEventListener('auxclick', (e) => {
  if (e.button === 1) {
    const row = e.target.closest('.tab');
    if (row) closeTab(Number(row.dataset.id));
  }
});
tabList.addEventListener('keydown', async (e) => {
  if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
    const row = e.target.closest('.tab');
    if (row) {
      e.preventDefault();
      openTabContext(row);
    }
    return;
  }
  if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
  if (e.altKey && !e.shiftKey) return;
  e.preventDefault();
  const direction = e.key === 'ArrowRight' ? 1 : -1;
  if (!e.altKey || !e.shiftKey) {
    cycle(direction);
    return;
  }
  e.stopPropagation();
  const id = Number(e.target.closest('.tab')?.dataset.id);
  const from = state.tabs.findIndex(tab => tab.id === id);
  if (from < 0 || !state.tabs[from + direction]) return;
  const before = state.tabs[from + (direction < 0 ? -1 : 2)]?.id ?? null;
  if (await run('move_tab', { id, before })) {
    await resync();
    revealTab(tabList.querySelector('[data-id="' + id + '"]'));
  }
});

tabList.addEventListener('dragstart', (e) => e.preventDefault());
tabList.addEventListener('pointerdown', (e) => {
  const row = e.target.closest('.tab-select')?.closest('.tab');
  if (e.button !== 0 || !e.isPrimary || !row || tabDrag) return;
  finishTabSettle?.();
  tabDrag = { row, id: Number(row.dataset.id), pointer: e.pointerId, originX: e.clientX, originY: e.clientY };
});
function liftTab(drag) {
  const bounds = drag.row.getBoundingClientRect();
  drag.offset = drag.originX - bounds.left;
  drag.top = bounds.top;
  drag.ghost = drag.row.cloneNode(true);
  drag.ghost.classList.add('tab-ghost');
  drag.ghost.setAttribute('aria-hidden', 'true');
  drag.ghost.inert = true;
  drag.ghost.style.width = bounds.width + 'px';
  drag.ghost.style.height = bounds.height + 'px';
  drag.ghost.style.transform = tabTranslation(bounds.left, bounds.top);
  drag.returnFocus = drag.row.contains(document.activeElement);
  document.body.append(drag.ghost);
  drag.row.classList.add('moving');
  document.body.classList.add('tab-dragging');
  tabList.classList.add('is-reordering');
  if (liquidGlass.animated()) {
    drag.ghost.style.translate = '0 -2px';
    drag.lift = drag.ghost.animate([{ translate: '0 0px' }, { translate: '0 -2px' }], {
      duration: 140, easing: 'cubic-bezier(.18,.82,.24,1)',
    });
  }
}
function tabTranslation(x, y) {
  const density = window.devicePixelRatio || 1;
  return 'translate3d(' + Math.round(x * density) / density + 'px,' + Math.round(y * density) / density + 'px,0)';
}
function markTabDrop() {
  if (!tabDrag?.moving) return;
  const drag = tabDrag;
  drag.frame = 0;
  const strip = tabStrip.getBoundingClientRect();
  const offset = drag.x < strip.left + 28 ? -14 : drag.x > strip.right - 28 ? 14 : 0;
  const previous = tabStrip.scrollLeft;
  if (offset) tabStrip.scrollLeft += offset;
  const width = drag.row.offsetWidth;
  drag.left = drag.x - drag.offset;
  drag.y = drag.top + Math.max(-5, Math.min(14, (drag.yPointer - drag.originY) * .30));
  drag.ghost.style.transform = tabTranslation(drag.left, drag.y);
  const center = drag.left + width / 2 - strip.left + tabStrip.scrollLeft;
  const rows = Array.from(tabList.querySelectorAll('.tab:not([hidden])'));
  const from = rows.indexOf(drag.row);
  const remaining = rows.filter(row => row !== drag.row);
  const before = remaining.find(row => center < row.offsetLeft + row.offsetWidth / 2);
  const to = before ? remaining.indexOf(before) : remaining.length;
  drag.before = before ? Number(before.dataset.id) : null;
  if (drag.to !== to || drag.width !== width || drag.from !== from) {
    drag.to = to;
    drag.from = from;
    drag.width = width;
    const displacement = width + parseFloat(getComputedStyle(tabList).columnGap);
    rows.forEach((row, index) => {
      const shift = index > from && index <= to ? -displacement
        : index < from && index >= to ? displacement : 0;
      row.style.setProperty('--tab-offset', shift + 'px');
    });
  }
  if (tabStrip.scrollLeft !== previous) drag.frame = requestAnimationFrame(markTabDrop);
}
window.addEventListener('pointermove', (e) => {
  if (!tabDrag || e.pointerId !== tabDrag.pointer) return;
  const drag = tabDrag;
  if (!drag.moving) {
    if (Math.abs(e.clientX - drag.originX) < 5 || Math.abs(e.clientY - drag.originY) > 24) return;
    drag.moving = true;
    tabList.setPointerCapture(e.pointerId);
    liftTab(drag);
  }
  drag.x = e.clientX;
  drag.yPointer = e.clientY;
  if (!drag.frame) drag.frame = requestAnimationFrame(markTabDrop);
});
async function finishTabDrag(e, commit) {
  if (!tabDrag || e.pointerId !== tabDrag.pointer) return;
  const drag = tabDrag;
  if (drag.moving && commit) {
    cancelAnimationFrame(drag.frame);
    drag.x = e.clientX;
    drag.yPointer = e.clientY;
    markTabDrop();
  }
  tabDrag = null;
  if (!drag.moving) return;
  cancelAnimationFrame(drag.frame);
  suppressTabClickUntil = performance.now() + 90;
  document.body.classList.remove('tab-dragging');
  const tidy = () => {
    if (finishTabSettle !== tidy) return;
    tabList.classList.remove('is-reordering');
    for (const row of tabList.children) row.style.removeProperty('--tab-offset');
    drag.row.classList.remove('moving');
    drag.ghost.remove();
    finishTabSettle = null;
    if (drag.returnFocus && document.activeElement === document.body && drag.row.isConnected) {
      drag.row.firstElementChild.focus({ preventScroll: true });
    }
  };
  finishTabSettle = tidy;
  const strip = tabStrip.getBoundingClientRect();
  const valid = commit && e.clientY >= strip.top - 22 && e.clientY <= strip.bottom + 22;
  if (valid && drag.from !== drag.to && drag.row.isConnected) {
    if (await run('move_tab', { id: drag.id, before: drag.before ?? null })) await resync();
  }
  if (finishTabSettle !== tidy) return;
  tabList.classList.remove('is-reordering');
  for (const row of tabList.children) row.style.removeProperty('--tab-offset');
  if (!drag.row.isConnected || !liquidGlass.animated()) return tidy();
  const destination = drag.row.getBoundingClientRect();
  const lift = getComputedStyle(drag.ghost).translate;
  drag.lift?.cancel();
  const snap = drag.ghost.animate([
    { transform: drag.ghost.style.transform, translate: lift },
    { transform: tabTranslation(destination.left, destination.top), translate: '0 0px' },
  ], { duration: 205, easing: 'cubic-bezier(.17,.86,.27,1)', fill: 'forwards' });
  snap.finished.then(tidy, tidy);
  if (!valid && drag.row.classList.contains('active')) {
    snap.finished.then(() => revealTab(drag.row), () => {});
  }
}
window.addEventListener('pointerup', (e) => finishTabDrag(e, true));
window.addEventListener('pointercancel', (e) => finishTabDrag(e, false));
tabList.addEventListener('lostpointercapture', (e) => finishTabDrag(e, false));
tabList.addEventListener('click', (e) => {
  if (e.detail && performance.now() < suppressTabClickUntil) {
    e.preventDefault();
    e.stopImmediatePropagation();
  }
}, { capture: true });

async function newTab(privateTab = false) {
  closeLayer();
  if (await run('add_tab', { private: privateTab })) {
    await resync();
    focusAddress();
  }
}
function selectTab(id) {
  closeLayer();
  editAddress = false;
  return run('activate_tab', { id });
}
function closeTab(id) {
  return run('close_tab', { id });
}
function cycle(direction) {
  const tabs = state.tabs;
  if (!tabs.length) return;
  const at = tabs.findIndex((tab) => tab.id === state.activeTabId);
  selectTab(tabs[(at + direction + tabs.length) % tabs.length].id);
}

function glassPage() {
  const id = state.activeTabId;
  const chromeHeight = chrome.offsetHeight;
  return {
    key: id && !state.private ? [id, window.innerWidth, window.devicePixelRatio, viewportRevision, chromeHeight, state.currentUrl].join(':') : null,
    read: id && isWindows && !state.private ? () => core.invoke('glass_frame', { id }) : null,
  };
}
let glassScrollWatch;
let glassScrollPending = false;
let glassScrollTimer;
let glassStream;
function streamGlass(pageKey) {
  if (!isWindows || (glassStream?.key ?? null) === pageKey) return;
  const previous = glassStream;
  glassStream = null;
  if (!pageKey) {
    if (previous) core.invoke('stop_glass_stream').catch(() => {});
    return;
  }
  const frames = new core.Channel();
  const stream = glassStream = { key: pageKey, frames };
  frames.onmessage = packet => {
    if (glassStream === stream) liquidGlass.live(pageKey, packet);
  };
  core.invoke('set_glass_stream', { id: state.activeTabId, frames }).catch(() => {});
}

function watchGlassScroll(pageKey) {
  if (glassScrollWatch?.key === pageKey) return;
  clearTimeout(glassScrollTimer);
  glassScrollWatch = pageKey ? { key: pageKey, id: state.activeTabId } : null;
  waitGlassScroll();
}

async function waitGlassScroll() {
  if (!glassScrollWatch || glassScrollPending || document.hidden) return;
  const watch = glassScrollWatch;
  const started = performance.now();
  glassScrollPending = true;
  try {
    if (await core.invoke('wait_glass_scroll', { id: watch.id }) && glassScrollWatch === watch) {
      liquidGlass.pageMoved(watch.key);
    }
  } catch {
    // The page can navigate or close while the passive scroll listener is waiting.
  } finally {
    glassScrollPending = false;
    if (glassScrollWatch) {
      glassScrollTimer = setTimeout(waitGlassScroll, Math.max(0, 60 - (performance.now() - started)));
    }
  }
}
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    streamGlass(null);
    watchGlassScroll(null);
  } else if (currentOverlay) {
    setLayer();
  }
});
document.addEventListener('glass-fallback', () => {
  streamGlass(null);
  watchGlassScroll(null);
});
const reloadFrame = $('reload-frame');
let reloadTransition;
let reloadTimer;
let reloadFade;
let passiveOverlay = false;

function clearReloadFrame(fade = false) {
  clearTimeout(reloadTimer);
  reloadTransition = undefined;
  reloadFade?.cancel();
  if (reloadFrame.hidden) return;
  if (fade && liquidGlass.animated()) {
    const motion = reloadFrame.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 135, fill: 'forwards' });
    reloadFade = motion;
    motion.finished.then(() => { if (reloadFade === motion) clearReloadFrame(); }, () => {});
    return;
  }
  reloadFade = undefined;
  reloadFrame.hidden = true;
  reloadFrame.removeAttribute('src');
  setLayer();
}

function updateReloadFrame(next) {
  const job = reloadTransition;
  if (!job) return;
  if (next.activeTabId !== job.id || next.currentUrl !== job.address || next.failed || next.mediaFullscreen) {
    clearReloadFrame();
  } else if (next.loading) {
    job.loading = true;
  } else if (job.loading) {
    clearReloadFrame(true);
  }
}

async function reloadWithTransition() {
  await settingsQueue;
  const id = state.activeTabId;
  if (!id || !isWindows || state.loading || state.failed || state.private || state.mediaFullscreen || !liquidGlass.animated()) {
    return run('tab_action', { action: 'reload', id });
  }
  const job = { id, address: state.currentUrl, revision: layerRevision };
  reloadTransition = job;
  const { read } = glassPage();
  const frame = read().then(async sample => {
    if (!sample?.image || sample.image.length > 3_000_000) return null;
    const image = new Image();
    image.src = 'data:image/jpeg;base64,' + sample.image;
    await image.decode();
    return image;
  }).catch(() => null);
  const image = await Promise.race([frame, new Promise(resolve => setTimeout(resolve, 85))]);
  if (reloadTransition !== job || job.revision !== layerRevision) return;
  if (image) {
    reloadFrame.src = image.src;
    reloadFrame.hidden = false;
    setLayer();
    await Promise.resolve();
    await syncOverlay();
    if (reloadTransition !== job) return;
    reloadTimer = setTimeout(() => clearReloadFrame(true), 390);
  } else {
    reloadTransition = undefined;
  }
  const result = await run('tab_action', { action: 'reload', id });
  if (!result && reloadTransition === job) clearReloadFrame();
  return result;
}

let overlaySync = Promise.resolve();
function syncOverlay() {
  if (overlayPending || sentOverlay === currentOverlay) return overlaySync;
  overlayPending = true;
  const pixels = currentOverlay;
  overlaySync = (async () => {
    const applied = await run('set_ui_overlay', { pixels });
    if (applied) sentOverlay = pixels;
    overlayPending = false;
    if (currentOverlay !== pixels) await syncOverlay();
  })();
  return overlaySync;
}
function prepareGlass() {
  if (state.loading || document.hidden) return;
  const { key, read } = glassPage();
  liquidGlass.prepare(key, read);
}
for (const trigger of [$('menu-button'), $('downloads-button'), $('extensions-button'), $('site-icon'), address]) {
  trigger.addEventListener('pointerenter', () => {
    clearTimeout(glassIntent);
    glassIntent = setTimeout(prepareGlass, 80);
  });
  trigger.addEventListener('pointerleave', () => clearTimeout(glassIntent));
}

function setLayer() {
  if (layerQueued) return;
  layerQueued = true;
  queueMicrotask(() => {
    layerQueued = false;
    positionSiteDialog();
    const dialog = [siteDialog(), groupEditor, confirmDialog, bookmarkEditor].find(item => item.open);
    const surface = dialog ?? (!panel.hidden ? settingsPanel : [pageMenu(), addressContext, siteControls(), bookmarkMenu, ...barContexts, downloads, extensions, updatePanel, menu, suggest, findPanel()].find(item => !item.hidden))
      ?? ($('page-problem').hidden ? null : $('page-problem-card'));
    const finding = surface === findPanel();
    const trigger = surface === downloads ? $('downloads-button')
      : surface === extensions ? $('extensions-button') : surface === updatePanel ? $('update-button') : null;
    if (trigger) alignToolbarPopup(surface, trigger);
    if (surface === siteControls()) alignPopup(surface, $('site-icon').getBoundingClientRect().left);
    if (surface && !tabPreview.hidden) closeTabPreview();
    backdrop.hidden = !surface || finding || surface.id === 'page-problem-card' || !panel.hidden || Boolean(dialog);
    chrome.inert = !panel.hidden || !welcome.hidden || Boolean(dialog);
    $('site-icon').setAttribute('aria-expanded', String(!siteControls().hidden));
    $('menu-button').setAttribute('aria-expanded', String(!menu.hidden));
    $('downloads-button').setAttribute('aria-expanded', String(!downloads.hidden));
    $('extensions-button').setAttribute('aria-expanded', String(!extensions.hidden));
    $('update-button').setAttribute('aria-expanded', String(!updatePanel.hidden));
    clearTimeout(layerTimer);
    if (!reloadFrame.hidden) {
      currentOverlay = 10000;
    } else if (surface) {
      currentOverlay = finding && $('page-problem').hidden ? findPanel().offsetHeight + 40 : 10000;
    } else if (!tabPreview.hidden) {
      currentOverlay = tabPreview.offsetHeight + 16;
    } else if (!surface && currentOverlay) {
      // Keep the chrome at one size until the exit finishes, including rapid close/reopen clicks.
      layerTimer = setTimeout(() => {
        currentOverlay = 0;
        syncOverlay();
      }, liquidGlass.animated() && (liquidGlass.active() || !passiveOverlay) ? 155 : 0);
    }
    passiveOverlay = !surface && (!tabPreview.hidden || !reloadFrame.hidden);
    const layoutReady = syncOverlay();
    const { key, read } = glassPage();
    const glassSurface = surface ?? (tabPreview.hidden ? null : tabPreview);
    const useSnapshot = Boolean(glassSurface) && (!dialog || dialog.hasAttribute('data-store-install'))
      && glassSurface.id !== 'page-problem-card' && !glassSurface.hasAttribute('data-private');
    const liveKey = useSnapshot && read && glassSurface !== tabPreview && !document.hidden
      && !liquidGlass.usingFallback(glassSurface, key) ? key : null;
    streamGlass(liveKey);
    liquidGlass.show(glassSurface, key, useSnapshot ? read : null, useSnapshot ? layoutReady : null, Boolean(liveKey));
    watchGlassScroll(liveKey);
  });
}
function hideSuggestions() {
  clearTimeout(suggestionTimer);
  suggestionRequest++;
  selectedSuggestion = -1;
  suggestionRows = [];
  suggest.hidden = true;
  address.setAttribute('aria-expanded', 'false');
  address.removeAttribute('aria-activedescendant');
  setLayer();
}
function closeLayer() {
  layerRevision++;
  closeTabPreview();
  clearReloadFrame();
  closeFind();
  $('vault-secret').value = '';
  closeBookmarkMenu();
  contextTabId = undefined;
  tabContextAnchor = undefined;
  for (const popup of barContexts) popup.hidden = true;
  if (!addressContext.hidden) {
    editAddress = false;
    address.value = displayUrl(state.currentUrl ?? '');
  }
  addressContext.hidden = true;
  siteControls().hidden = true;
  closePageMenu();
  menu.hidden = true;
  downloads.hidden = true;
  extensions.hidden = true;
  updatePanel.hidden = true;
  clearTimeout(downloadTimer);
  panel.hidden = true;
  panelReturnFocus = undefined;
  currentPanel = '';
  hideSuggestions();
}
function dismissLayer() {
  const folderButton = bookmarkMenu.hidden ? null : bookmarkAnchor;
  const target = tabContextAnchor ?? (!siteControls().hidden ? $('site-icon') : !pageMenu().hidden ? null
    : !downloads.hidden ? $('downloads-button') : !extensions.hidden ? $('extensions-button')
    : !updatePanel.hidden ? $('update-button') : !panel.hidden ? panelReturnFocus : !menu.hidden ? $('menu-button') : address);
  const inPage = !pageMenu().hidden;
  closeLayer();
  const revision = layerRevision;
  if (inPage) {
    run('activate_tab', { id: state.activeTabId });
    return;
  }
  run('focus_chrome').then(() => {
    if (revision !== layerRevision) return;
    if ([bookmarkMenu, ...barContexts, addressContext, siteControls(), pageMenu(), menu, panel, downloads, extensions, updatePanel, suggest].every(layer => layer.hidden)) {
      const previous = folderButton ?? target;
      (previous?.getClientRects().length ? previous : $('menu-button')).focus({ preventScroll: true });
    }
  });
}

const downloadSizes = new Intl.NumberFormat('ru-RU', { maximumFractionDigits: 1 });
const downloadLabels = {
  running: 'Загружается',
  paused: 'На паузе',
  complete: 'Загружен',
  interrupted: 'Прервано',
  canceled: 'Отменено'
};
let downloadTimer;
let downloadRequest = 0;
const downloadSnapshots = new WeakMap();

function formatBytes(bytes) {
  const unit = Math.min(3, Math.floor(Math.log(Math.max(1, bytes)) / Math.log(1024)));
  return downloadSizes.format(bytes / 1024 ** unit) + ' ' + ['Б', 'КБ', 'МБ', 'ГБ'][unit];
}

function renderDownloadRows(items) {
  const list = $('download-rows');
  const known = new Map(Array.from(list.children, row => [Number(row.dataset.id), row]));
  list.hidden = items.length === 0;
  list.tabIndex = items.length ? 0 : -1;
  $('downloads-empty').hidden = items.length > 0;
  items.forEach((item, index) => {
    let row = known.get(item.id);
    if (!row) {
      row = document.createElement('article');
      row.className = 'download-item';
      row.dataset.id = item.id;
      const text = document.createElement('div');
      text.className = 'item-text';
      const meter = document.createElement('progress');
      meter.setAttribute('aria-label', 'Ход загрузки');
      meter.className = 'download-meter';
      const meta = toText('div', 'download-meta', '');
      meta.append(toText('span', 'download-status', ''), toText('span', 'item-subtitle download-size', ''));
      text.append(toText('strong', 'item-title', ''), meta, meter, toText('p', 'download-error', ''));
      const file = toText('span', 'download-file', '');
      file.setAttribute('aria-hidden', 'true');
      row.append(file, text, toText('div', 'download-actions', ''));
    }
    known.delete(item.id);
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] ?? null);
    const previous = downloadSnapshots.get(row);
    if (previous && previous.status === item.status && previous.received === item.received
        && previous.total === item.total && previous.name === item.name && previous.error === item.error
        && previous.can_resume === item.can_resume && previous.source_page === item.source_page) return;
    downloadSnapshots.set(row, item);
    const title = row.querySelector('.item-title');
    if (!previous || previous.name !== item.name) {
      title.textContent = title.title = item.name;
      const extension = item.name.match(/\.([a-z0-9]{1,4})$/i)?.[1];
      row.querySelector('.download-file').replaceChildren(extension?.toUpperCase() ?? icon('file'));
    }
    const status = downloadLabels[item.status] ?? item.status;
    row.dataset.status = item.status;
    row.classList.toggle('download-draggable', isWindows && item.status === 'complete');
    const active = item.status === 'running' || item.status === 'paused';
    row.querySelector('.download-status').textContent = active && item.total > 0
      ? status + ' ' + Math.min(100, Math.floor(item.received * 100 / item.total)) + ' %'
      : status;
    const size = item.total > 0 && item.status !== 'complete'
      ? formatBytes(item.received) + ' из ' + formatBytes(item.total)
      : item.received ? formatBytes(item.received) : '';
    row.querySelector('.download-size').textContent = size;
    const error = row.querySelector('.download-error');
    error.textContent = item.error ?? '';
    error.hidden = !item.error;
    const meter = row.querySelector('progress');
    meter.hidden = !active;
    if (item.total > 0) {
      meter.max = item.total;
      meter.value = Math.min(item.received, item.total);
    } else {
      meter.removeAttribute('value');
    }
    const actions = [];
    if (item.status === 'running') actions.push(['pause', 'Пауза', 'pause']);
    else if (item.can_resume) actions.push(['resume', 'Возобновить', 'play']);
    if (item.status === 'running' || item.status === 'paused' || item.can_resume) {
      actions.push(['cancel', 'Отменить загрузку', 'close']);
    }
    if (item.status === 'complete') {
      if (isWindows) actions.push(['open', 'Открыть файл', 'external']);
      actions.push(['folder', 'Показать в папке', 'folder']);
    }
    if (item.source_page && !item.can_resume && ['interrupted', 'canceled'].includes(item.status)) {
      actions.push(['source', 'Открыть страницу загрузки', 'external']);
    }
    const signature = actions.map(([action]) => action).join(',');
    if (row.dataset.actions !== signature) {
      const controls = row.querySelector('.download-actions');
      const restoreFocus = controls.contains(document.activeElement);
      row.dataset.actions = signature;
      controls.replaceChildren(...actions.map(([action, label, glyph]) =>
        button(label, glyph, action === 'cancel' ? 'icon-button action-danger' : action === 'open' || action === 'resume' ? 'icon-button action-emphasis' : 'icon-button', async () => {
          if (await run('download_action', { id: item.id, action })) {
            if (action === 'source') dismissLayer();
            else refreshDownloads();
          }
        })));
      if (item.status === 'complete' && isWindows) {
        const open = controls.firstElementChild;
        open.classList.add('download-open');
        open.append(toText('span', '', 'Открыть'));
      }
      if (restoreFocus && !downloads.hidden) (controls.firstElementChild ?? $('downloads-folder')).focus({ preventScroll: true });
    }
  });
  for (const row of known.values()) row.remove();
}

let downloadDrag;
$('download-rows').addEventListener('pointerdown', e => {
  if (!e.isPrimary || e.button !== 0 || e.target.closest('button')) return;
  const row = e.target.closest('.download-draggable');
  if (row) downloadDrag = { pointer: e.pointerId, id: Number(row.dataset.id), x: e.clientX, y: e.clientY };
});
window.addEventListener('pointermove', e => {
  const drag = downloadDrag;
  if (drag?.pointer !== e.pointerId) return;
  if (!(e.buttons & 1) || downloads.hidden) { downloadDrag = undefined; return; }
  if (Math.hypot(e.clientX - drag.x, e.clientY - drag.y) < 6) return;
  downloadDrag = undefined;
  e.preventDefault();
  run('download_action', { id: drag.id, action: 'drag' });
});
for (const type of ['pointerup', 'pointercancel', 'blur']) window.addEventListener(type, () => { downloadDrag = undefined; });

async function refreshDownloads() {
  clearTimeout(downloadTimer);
  if (downloads.hidden) return;
  const request = ++downloadRequest;
  const items = await run('downloads_state');
  if (downloads.hidden || request !== downloadRequest || !Array.isArray(items)) return;
  renderDownloadRows(items);
  if (items.some(item => item.status === 'running')) {
    downloadTimer = setTimeout(refreshDownloads, 340);
  }
}

function toggleDownloads() {
  if (!downloads.hidden) return dismissLayer();
  closeLayer();
  downloads.hidden = false;
  setLayer();
  refreshDownloads();
  run('focus_chrome').then(() => {
    if (!downloads.hidden) $('downloads-close').focus({ preventScroll: true });
  });
}

function toggleExtensions() {
  if (!extensions.hidden) return dismissLayer();
  closeLayer();
  extensions.hidden = false;
  setLayer();
  const list = $('extensions-quick-list');
  list.replaceChildren(toText('p', 'muted', 'Загрузка…'));
  loadBrowserExtensions(list, true);
  run('focus_chrome').then(() => {
    if (!extensions.hidden) $('extensions-manage').focus({ preventScroll: true });
  });
}

async function focusAddress() {
  closeLayer();
  await run('focus_chrome');
  address.focus({ preventScroll: true });
  address.select();
}
function navigate(input) {
  editAddress = false;
  closeLayer();
  address.blur();
  return run('navigate', { input });
}

function restoreAddressEdit() {
  const saved = addressEdit;
  closeLayer();
  addressEdit = undefined;
  if (!saved) return false;
  address.focus({ preventScroll: true });
  address.value = saved.value;
  address.setSelectionRange(saved.start, saved.end);
  return true;
}

async function addressAction(action) {
  const saved = addressEdit;
  if (!restoreAddressEdit()) return;
  const selected = saved.value.slice(saved.start, saved.end);
  try {
    if (action === 'select') {
      address.select();
      return;
    }
    if (action === 'copy' || action === 'cut') {
      await navigator.clipboard.writeText(selected);
      if (action === 'copy') return;
    }
    const text = action === 'cut' ? '' : isWindows ? await core.invoke('clipboard_text') : await navigator.clipboard.readText();
    const input = text.replace(/[\r\n]+/g, ' ');
    if (document.activeElement !== address || address.value !== saved.value || state.activeTabId !== saved.tab) return;
    if (action === 'go') {
      if (input.trim()) navigate(input.trim());
      return;
    }
    address.setRangeText(input, saved.start, saved.end, 'end');
    address.dispatchEvent(new Event('input'));
  } catch (error) {
    toast(typeof error === 'string' ? error : 'Не удалось прочитать или изменить буфер обмена');
  }
}

address.addEventListener('contextmenu', e => {
  e.preventDefault();
  if (document.activeElement !== address && addressContext.hidden) address.focus({ preventScroll: true });
  if (addressContext.hidden) {
    addressEdit = { value: address.value, start: address.selectionStart, end: address.selectionEnd, tab: state.activeTabId };
  }
  closeLayer();
  const items = [contextHeading('link', 'Адресная строка')];
  for (const [action, label, glyph] of [
    ['cut', 'Вырезать', 'cut'], ['copy', 'Копировать', 'copy'],
    ['paste', 'Вставить', 'clipboard'], ['go', 'Вставить и перейти', 'arrow'],
    ['select', 'Выделить всё', 'edit'],
  ]) {
    const item = contextItem(label, glyph, () => addressAction(action));
    if (action === 'go') item.classList.add('context-primary');
    item.disabled = (action === 'cut' || action === 'copy') && addressEdit.start === addressEdit.end ||
      action === 'select' && !addressEdit.value;
    items.push(item);
  }
  addressContext.querySelector('.menu-items').replaceChildren(...items);
  addressContext.hidden = false;
  alignPopup(addressContext, e.clientX || address.getBoundingClientRect().left);
  setLayer();
  addressContext.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
});
address.addEventListener('focus', () => {
  if ([menu, downloads, extensions, updatePanel, bookmarkMenu, ...barContexts].some(popup => !popup.hidden)) closeLayer();
  editAddress = true;
  address.select();
});
address.addEventListener('blur', () => {
  if (!addressContext.hidden) return;
  editAddress = false;
  address.value = displayUrl(state.currentUrl ?? '');
  hideSuggestions();
});
function openSuggestion(match) {
  if (match.kind === 'tab') return selectTab(match.id);
  return navigate(match.url);
}
function suggestionText(tag, text, query) {
  const label = document.createElement(tag);
  const start = text.toLowerCase().indexOf(query.toLowerCase());
  if (start < 0) label.textContent = text;
  else {
    const end = start + query.length;
    label.append(text.slice(0, start), toText('mark', '', text.slice(start, end)), text.slice(end));
  }
  return label;
}
address.addEventListener('input', () => {
  hideSuggestions();
  const value = address.value.trim();
  if (!value) return;
  const request = suggestionRequest;
  suggestionTimer = setTimeout(async () => {
    let matches;
    try { matches = await core.invoke('suggest', { q: value }); } catch { return; }
    if (request !== suggestionRequest || document.activeElement !== address) return;
    if (!matches.length) return hideSuggestions();
    suggestionRows = matches;
    suggestions.replaceChildren(...matches.map((match, index) => {
      const option = document.createElement('button');
      option.className = 'suggestion';
      option.type = 'button';
      option.tabIndex = -1;
      option.id = 'suggestion-' + index;
      option.setAttribute('role', 'option');
      option.setAttribute('aria-selected', 'false');
      const words = document.createElement('span');
      const subtitle = match.kind === 'tab' ? 'Перейти к вкладке · ' + displayUrl(match.url) : match.url;
      words.append(suggestionText('strong', match.title || match.url, value), suggestionText('small', subtitle, value));
      const glyph = match.kind === 'tab' ? 'external' : match.kind === 'bookmark' ? 'star' : 'history';
      option.append(icon(glyph), words);
      option.addEventListener('pointerdown', (event) => event.preventDefault());
      option.addEventListener('click', () => openSuggestion(match));
      return option;
    }));
    suggest.hidden = false;
    suggestions.scrollTop = 0;
    const bounds = $('omnibox').getBoundingClientRect();
    suggest.style.width = Math.min(innerWidth - 16, Math.max(bounds.width, 195)) + 'px';
    alignPopup(suggest, bounds.left);
    address.setAttribute('aria-expanded', 'true');
    setLayer();
  }, 105);
});
$('omnibox').addEventListener('submit', (e) => {
  e.preventDefault();
  const selected = suggestionRows[selectedSuggestion];
  if (selected) openSuggestion(selected);
  else navigate(address.value.trim());
});
address.addEventListener('keydown', (e) => {
  if (e.isComposing || !suggestionRows.length || !['ArrowUp', 'ArrowDown'].includes(e.key)) return;
  e.preventDefault();
  const length = suggestionRows.length;
  selectedSuggestion = e.key === 'ArrowDown'
    ? (selectedSuggestion + 1) % length
    : selectedSuggestion <= 0 ? length - 1 : selectedSuggestion - 1;
  Array.from(suggestions.children).forEach((row, index) => {
    row.setAttribute('aria-selected', String(index === selectedSuggestion));
  });
  const chosen = suggestions.children[selectedSuggestion];
  address.setAttribute('aria-activedescendant', chosen.id);
  chosen.scrollIntoView({ block: 'nearest' });
});

const settingsControls = [...document.querySelectorAll('[data-setting]')];
const settingsSections = [...$('view-settings').querySelectorAll('.settings-section')];
const sliderValues = [...$('view-settings').querySelectorAll('[data-range-for]')];
const settingsJumpButtons = [...$('settings-jump').querySelectorAll('[data-settings-target]')];
let settingsSectionFrame;
function updateSettingsSection() {
  if (settingsSectionFrame || $('view-settings').hidden || panel.hidden) return;
  settingsSectionFrame = requestAnimationFrame(() => {
    settingsSectionFrame = undefined;
    if ($('view-settings').hidden || panel.hidden) return;
    const body = $('panel-body');
    const visible = settingsSections.filter(section => !section.hidden);
    const viewport = body.getBoundingClientRect();
    const edge = viewport.top + 46;
    const atBottom = body.scrollTop > 0 && body.scrollHeight - body.scrollTop - body.clientHeight < 2;
    const heading = document.activeElement?.closest('.settings-section-head h2');
    const headingTop = heading?.getBoundingClientRect().top;
    const current = atBottom
      ? (headingTop >= viewport.top && headingTop < viewport.bottom ? heading.closest('.settings-section') : visible.at(-1))
      : visible.findLast(section => section.getBoundingClientRect().top <= edge) ?? visible[0];
    for (const button of settingsJumpButtons) {
      if (button.dataset.settingsTarget === current?.id) button.setAttribute('aria-current', 'location');
      else button.removeAttribute('aria-current');
    }
  });
}
$('panel-body').addEventListener('scroll', updateSettingsSection, { passive: true });
function filterSettings() {
  $('panel-body').scrollTop = 0;
  const words = $('settings-filter').value.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
  let visible = 0;
  for (const section of settingsSections) {
    const heading = section.querySelector('h2').textContent;
    let matches = false;
    for (const card of section.querySelectorAll('.settings-card')) {
      const subtitle = card.previousElementSibling?.matches('h3') ? card.previousElementSibling : null;
      const prefix = `${heading} ${subtitle?.textContent ?? ''}`;
      const contains = (element) => words.every(word => `${prefix} ${element.textContent}`.toLocaleLowerCase().includes(word));
      const rows = [...card.querySelectorAll('.setting-row')];
      for (const row of rows) row.hidden = !contains(row);
      const found = rows.length ? rows.some(row => !row.hidden) : contains(card);
      card.hidden = !found;
      if (subtitle) subtitle.hidden = !found;
      if (found && !card.closest('#system-settings[hidden], #profile-data-cleanup[hidden]')) matches = true;
    }
    section.hidden = !matches;
    if (matches) visible++;
  }
  $('settings-filter-empty').hidden = visible !== 0;
  updateSettingsSection();
}
$('settings-filter').addEventListener('input', filterSettings);
for (const button of settingsJumpButtons) {
  button.addEventListener('click', () => {
    if ($('settings-filter').value) {
      $('settings-filter').value = '';
      filterSettings();
    }
    const section = $(button.dataset.settingsTarget);
    section.scrollIntoView({ block: 'start', behavior: liquidGlass.animated() ? 'smooth' : 'instant' });
    section.querySelector('h2').focus({ preventScroll: true });
    updateSettingsSection();
  });
}
const palette = [['#7c5cff', 'Фиолетовый'], ['#438cfc', 'Синий'], ['#3eade0', 'Голубой'], ['#2fac8c', 'Мятный'],
  ['#eea342', 'Янтарный'], ['#ec6c9d', 'Розовый'], ['#aa85d6', 'Сиреневый']];
for (const [color, label] of palette) {
  const swatch = document.createElement('button');
  swatch.type = 'button';
  swatch.className = 'swatch';
  swatch.dataset.color = color;
  swatch.title = label;
  swatch.setAttribute('aria-label', label);
  swatch.style.backgroundColor = color;
  swatch.addEventListener('click', () => changeSetting('accent', color, true));
  $('swatches').insertBefore(swatch, $('accent'));
}

const lightScheme = matchMedia('(prefers-color-scheme: light)');
function effectiveTheme(theme) {
  return theme === 'system' ? (lightScheme.matches ? 'light' : 'dark') : theme;
}
function applyGlassMaterial(settings) {
  root.style.setProperty('--alpha', settings.glass_opacity);
  root.style.setProperty('--blur', settings.blur_strength + 'px');
  root.classList.toggle('clear-glass', settings.blur_strength < 4 || settings.glass_opacity < .05);
  liquidGlass.repaint();
}

function updateRangeReadout(range, readout) {
  const value = range.valueAsNumber;
  const formatted = range.id === 'blur-strength' ? `${value} px` : `${Math.round(value * 100)} %`;
  readout.textContent = formatted;
  range.setAttribute('aria-valuetext', formatted);
  range.style.setProperty('--range-progress', `${100 * (value - Number(range.min)) / (Number(range.max) - Number(range.min))}%`);
}

lightScheme.addEventListener('change', () => {
  const settings = settingsDraft ?? state.settings;
  if (settings?.theme !== 'system') return;
  applySettings(settings);
  renderTabs();
  renderBookmarkStrip();
  if (currentPanel === 'tabs') renderTabList();
  if (currentPanel === 'bookmarks') renderBookmarks();
});

function applySettings(settings) {
  if (!settings) return;
  const theme = effectiveTheme(settings.theme);
  const signature = JSON.stringify([settings, theme]);
  if (signature === appliedSettings) return;
  appliedSettings = signature;
  root.dataset.theme = theme;
  root.classList.toggle('compact', settings.compact);
  root.classList.toggle('no-tabs', !settings.show_tab_row);
  root.classList.toggle('no-bookmark-bar', !settings.show_bookmark_bar);
  $('bookmark-bar').hidden = !settings.show_bookmark_bar;
  root.classList.toggle('no-motion', !settings.animations);
  root.classList.toggle('classic-glass', settings.optical_glass === false);
  root.classList.toggle('tab-previews', settings.tab_previews !== false);
  if (settings.tab_previews === false) closeTabPreview();
  root.style.setProperty('--accent', settings.accent);
  applyGlassMaterial(settings);
  root.style.setProperty('--scale', settings.ui_scale);
  $('tabs-row').hidden = settings.show_tab_row === false;
  $('tab-list').hidden = settings.show_tab_row;
  $('toolbar-newtab').hidden = settings.show_tab_row;
  $('compact-window-slot').hidden = settings.show_tab_row;
  const slot = settings.show_tab_row ? $('tabs-row') : $('compact-window-slot');
  if ($('window-controls').parentElement !== slot) slot.append($('window-controls'));
  for (const field of settingsControls) {
    const value = settings[field.dataset.setting];
    if (field.type === 'checkbox') field.checked = field.id === 'optical-glass' ? value !== false : value;
    else if (document.activeElement !== field || field.type !== 'text') {
      if (field.id === 'retention' && !Array.from(field.options).some((option) => Number(option.value) === value)) {
        field.add(new Option(value + ' дн.', value));
      }
      field.value = field.id === 'homepage' && !displayUrl(value) ? 'aurora://home' : value;
    }
  }
  for (const readout of sliderValues) {
    updateRangeReadout($(readout.dataset.rangeFor), readout);
  }
  $('reset-download-directory').disabled = !settings.download_directory;
  for (const swatch of document.querySelectorAll('.swatch')) {
    swatch.setAttribute('aria-pressed', String(swatch.dataset.color === settings.accent.toLowerCase()));
  }
}
function changeSetting(name, value, persist, field) {
  if (!state.settings) return;
  settingsDraft = { ...(settingsDraft ?? state.settings), [name]: value };
  if (!persist && (name === 'glass_opacity' || name === 'blur_strength')) {
    applyGlassMaterial(settingsDraft);
    updateRangeReadout(field, sliderValues.find(readout => readout.dataset.rangeFor === field.id));
    return;
  }
  applySettings(settingsDraft);
  if (!persist) return;
  const revision = ++latestSave;
  const snapshot = settingsDraft;
  settingsQueue = settingsQueue.then(async () => {
    // Each queued snapshot already includes all previously edited fields.
    if (revision !== latestSave) return;
    const saved = await run('save_settings', { settings: snapshot });
    if (saved) {
      const moved = saved.compact !== state.settings.compact || saved.show_tab_row !== state.settings.show_tab_row || saved.show_bookmark_bar !== state.settings.show_bookmark_bar;
      state.settings = saved;
      if (moved) refreshGlassViewport();
    }
    if (revision === latestSave && settingsDraft === snapshot) {
      settingsDraft = null;
      applySettings(state.settings);
      if (!saved) renderPinnedExtensions();
    }
  });
}
for (const field of settingsControls) {
  const value = () => (
    field.type === 'checkbox' ? field.checked :
      field.type === 'range' || Object.hasOwn(field.dataset, 'number') ? Number(field.value) : field.value
  );
  if (field.type === 'range' || field.type === 'color') {
    field.addEventListener('input', () => changeSetting(field.dataset.setting, value(), false, field));
  }
  field.addEventListener('change', () => changeSetting(field.dataset.setting, value(), true));
}
$('choose-download-directory').addEventListener('click', async () => {
  const directory = await run('choose_download_directory');
  if (typeof directory === 'string') changeSetting('download_directory', directory, true);
});
$('reset-download-directory').addEventListener('click', () => changeSetting('download_directory', '', true));
$('choose-download-directory').hidden = !isWindows;
$('reset-download-directory').hidden = !isWindows;
$('download-directory').readOnly = isWindows;

const migrationSelect = $('migration-source');
const migrationButton = $('migration-start');
const migrationPicker = $('migration-choose');
const migrationPreview = $('migration-preview');
const migrationRetry = $('migration-retry');
const migrationFields = ['tabs', 'history', 'bookmarks', 'downloads'];
let migrationSources = [];
let migrationBusy = false;
let migrationRetryFields;
let accountRevision = 0;
migrationPicker.hidden = !isWindows;

function migrationStatus(id, text) {
  const status = $(id);
  status.textContent = text;
  status.hidden = !text;
}

function updateMigrationOptions() {
  const source = migrationSources.find(item => item.id === migrationSelect.value);
  migrationSelect.disabled = migrationBusy || !migrationSources.length;
  $('migration-rescan').disabled = migrationBusy;
  migrationPicker.disabled = migrationBusy;
  for (const key of migrationFields) $('migration-' + key).disabled = !source?.[key] || migrationBusy;
  $('migration-retention').disabled = $('migration-history').disabled || !$('migration-history').checked;
  migrationButton.disabled = migrationBusy || !migrationFields.some(key => !$('migration-' + key).disabled && $('migration-' + key).checked);
  const hint = $('migration-hint');
  hint.textContent = migrationBusy ? 'Проверяем данные…' : !source ? 'Выберите найденный профиль или укажите его папку.'
    : migrationButton.disabled ? 'Отметьте хотя бы один тип данных, доступный в этом профиле.' : '';
  hint.hidden = !hint.textContent;
  migrationPreview.disabled = migrationButton.disabled;
  migrationRetry.hidden = !migrationRetryFields;
  migrationRetry.disabled = migrationBusy;
}

function renderMigrationSources(sources, selected) {
  migrationSources = sources;
  const options = sources.map(source => new Option(source.browser + ' · ' + source.profile, source.id));
  migrationSelect.replaceChildren(...(options.length ? options : [new Option('Браузеры не обнаружены', '')]));
  if (sources.some(source => source.id === selected)) migrationSelect.value = selected;
  if (migrationSelect.value !== selected) resetMigrationReport();
}

async function refreshMigrationSources() {
  if (migrationBusy) return;
  migrationBusy = true;
  updateMigrationOptions();
  const selected = migrationSelect.value;
  const sources = await run('browser_sources');
  if (Array.isArray(sources)) renderMigrationSources(sources, selected);
  migrationBusy = false;
  updateMigrationOptions();
}

migrationPicker.addEventListener('click', async () => {
  migrationBusy = true;
  updateMigrationOptions();
  const sources = await run('choose_browser_source');
  if (Array.isArray(sources) && sources.length) {
    resetMigrationReport();
    renderMigrationSources([
      ...migrationSources.filter(source => !source.id.startsWith('chosen:')),
      ...sources
    ], sources[0].id);
  }
  migrationBusy = false;
  updateMigrationOptions();
});

function summaryText(report, fields) {
  const lines = [];
  if (!fields || fields.tabs) lines.push('Вкладки — ' + report.tabs);
  if (!fields || fields.history) lines.push('История — ' + report.history);
  if (!fields || fields.bookmarks) {
    lines.push('Закладки — ' + report.bookmarks, 'На панели закладок — ' + report.bookmark_bar);
  }
  if (!fields || fields.downloads) lines.push('Журнал загрузок — ' + report.downloads);
  return [...lines, ...report.notices].join('\n');
}

function migrationPreviewText(report, fields) {
  return 'Найдено в профиле до проверки дублей и срока хранения.\n' + summaryText(report, fields);
}

function resetMigrationReport() {
  migrationRetryFields = undefined;
  migrationStatus('migration-status', '');
}

migrationSelect.addEventListener('change', () => {
  resetMigrationReport();
  updateMigrationOptions();
});
$('migration-rescan').addEventListener('click', refreshMigrationSources);
for (const key of migrationFields) $('migration-' + key).addEventListener('change', () => {
  resetMigrationReport();
  updateMigrationOptions();
});
$('migration-retention').addEventListener('change', () => {
  resetMigrationReport();
  updateMigrationOptions();
});

function selectedMigrationFields() {
  const fields = Object.fromEntries(migrationFields.map(key => {
    const field = $('migration-' + key);
    return [key, field.checked && !field.disabled];
  }));
  fields.keep_history = fields.history && $('migration-retention').checked;
  return fields;
}

async function runMigration(fields, preview = false) {
  if (migrationBusy || !migrationFields.some(key => fields[key])) return;
  const id = migrationSelect.value;
  migrationBusy = true;
  updateMigrationOptions();
  migrationStatus('migration-status', preview ? 'Читаем данные профиля…' : 'Перенос данных…');
  const result = await run(preview ? 'preview_browser_import' : 'import_browser', { id, fields });
  if (!preview && Array.isArray(result?.retry)) {
    const retry = Object.fromEntries(migrationFields.map(key => [key, fields[key] && result.retry.includes(key)]));
    retry.keep_history = retry.history && fields.keep_history;
    migrationRetryFields = migrationFields.some(key => retry[key]) ? retry : undefined;
  }
  migrationBusy = false;
  updateMigrationOptions();
  migrationStatus('migration-status', result && typeof result === 'object'
    ? (preview ? migrationPreviewText(result, fields) : summaryText(result, fields))
    : preview ? 'Не удалось прочитать данные для предпросмотра.' : 'Перенос завершился с ошибкой.');
}

migrationButton.addEventListener('click', () => runMigration(selectedMigrationFields()));
migrationPreview.addEventListener('click', () => runMigration(selectedMigrationFields(), true));
migrationRetry.addEventListener('click', () => {
  if (migrationRetryFields) runMigration(migrationRetryFields);
});

async function refreshPasswordAccounts() {
  if (!isWindows) return;
  const revision = ++accountRevision;
  const id = state.activeTabId;
  const url = state.currentUrl;
  const accounts = await run('password_accounts');
  if (revision !== accountRevision || id !== state.activeTabId || url !== state.currentUrl) return;
  $('migration-accounts-empty').hidden = Array.isArray(accounts) && accounts.length !== 0;
  renderLoginAccounts($('migration-account-list'), accounts, id, url);
}

function renderLoginAccounts(container, accounts, tab, url) {
  const visible = Array.isArray(accounts) ? accounts : [];
  container.replaceChildren(...visible.map(account => {
    const row = document.createElement('div');
    row.className = 'item';
    const label = toText('span', 'item-text', vaultAccountLabel(account));
    const fill = button('Заполнить', 'lock', 'pill', async () => {
      if (tab !== state.activeTabId || url !== state.currentUrl) return;
      fill.disabled = true;
      const result = await run('fill_password', { id: account.id, username: account.username, tab });
      fill.disabled = false;
      if (result) {
        closeLayer();
        toast(result === 'username' ? 'Имя пользователя заполнено. Продолжите вход на сайте.' : 'Данные входа заполнены');
      }
    });
    fill.append(' Заполнить');
    row.append(label, fill);
    return row;
  }));
}

$('migration-csv').hidden = $('migration-vault-info').hidden = $('migration-accounts').hidden = !isWindows;
const migrationFormats = { html: ['import_bookmark_html', 64], csv: ['import_password_csv', 8] };
async function importMigrationFile(format, file) {
  const [command, limit] = migrationFormats[format];
  if (file.size > limit * 1024 * 1024) throw new Error('Файл превышает допустимый размер.');
  if (format !== 'csv') return core.invoke(command, { payload: await file.text() });
  const bytes = new Uint8Array(await file.arrayBuffer());
  let payload;
  try {
    payload = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    throw new Error('Не удалось прочитать CSV в кодировке UTF-8.');
  } finally {
    bytes.fill(0);
  }
  return core.invoke(command, { payload });
}
function migrationFileSummary(format, result) {
  return format === 'csv'
    ? 'Добавлено паролей — ' + result.imported + '. Уже сохранено — ' + result.duplicates +
      '. Неподдерживаемых или неполных строк — ' + result.skipped + '.'
    : 'Добавлено закладок — ' + result.bookmarks + '. На панели закладок — ' + result.bookmark_bar + '.';
}
for (const format of Object.keys(migrationFormats)) {
  const trigger = $('migration-' + format);
  const field = $('migration-' + format + '-file');
  trigger.addEventListener('click', () => field.click());
  field.addEventListener('change', async () => {
    const file = field.files[0];
    field.value = '';
    if (!file) return;
    trigger.disabled = true;
    migrationStatus('migration-file-status', 'Чтение файла…');
    try {
      const result = await importMigrationFile(format, file);
      migrationStatus('migration-file-status', migrationFileSummary(format, result));
      if (format === 'csv') refreshPasswordAccounts();
    } catch (error) {
      migrationStatus('migration-file-status', error?.message ?? String(error));
    } finally {
      trigger.disabled = false;
    }
  });
}

const viewTitles = { settings: 'Настройки', tabs: 'Вкладки', bookmarks: 'Закладки', transfer: 'Перенос данных', profiles: 'Профили и пароли', plugins: 'Расширения', about: 'О браузере' };
const supportCategory = $('support-category');
const supportReport = $('support-report');
const supportCopy = $('support-copy');
let supportEnvironment = '';
function renderSupportReport() {
  supportReport.value = supportEnvironment ? `${supportEnvironment}\nПроблема: ${supportCategory.value}` : '';
  supportCopy.disabled = !supportReport.value;
}
async function loadSupportReport() {
  const report = await run('support_report');
  if (typeof report === 'string') supportEnvironment = report;
  renderSupportReport();
}
supportCategory.addEventListener('change', renderSupportReport);
supportCopy.addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(supportReport.value);
    toast('Отчёт скопирован');
  } catch {
    supportReport.select();
    toast('Скопируйте выделенный текст через Ctrl+C');
  }
});
$('support-open').addEventListener('click', async () => {
  await run('add_tab', { url: 'https://github.com/cyberangeldrip-source/aurora-browser/issues/new' });
  if (currentPanel === 'about') dismissLayer();
});
let panelViewMotion;
settingsPanel.addEventListener('glass-reveal', () => {
  if (!settingsPanel.contains(document.activeElement) && !groupEditor.open) {
    $('panel-close').focus({ preventScroll: true });
  }
});
function openPanel(view) {
  const opening = panel.hidden;
  const switching = !opening && view !== currentPanel;
  if (opening) {
    const active = document.activeElement;
    panelReturnFocus = !menu.hidden ? $('menu-button') : !extensions.hidden ? $('extensions-button') :
      chrome.contains(active) ? active : $('menu-button');
  }
  $('vault-secret').value = '';
  closeBookmarkMenu();
  contextTabId = undefined;
  tabContextAnchor = undefined;
  for (const popup of barContexts) popup.hidden = true;
  addressContext.hidden = true;
  siteControls().hidden = true;
  closePageMenu();
  menu.hidden = true;
  downloads.hidden = true;
  extensions.hidden = true;
  updatePanel.hidden = true;
  clearTimeout(downloadTimer);
  currentPanel = view;
  panel.hidden = false;
  hideSuggestions();
  for (const key of Object.keys(viewTitles)) {
    $('view-' + key).hidden = view !== key;
    panel.querySelector('[data-view="' + key + '"]').setAttribute('aria-current', String(view === key));
  }
  panel.querySelector('.panel-sidebar [aria-current="true"]').scrollIntoView({ block: 'nearest', inline: 'nearest' });
  $('panel-title').textContent = viewTitles[view];
  $('settings-search').hidden = $('settings-jump').hidden = view !== 'settings';
  $('panel-body').scrollTop = 0;
  if (view === 'settings') { updateSettingsSection(); loadSystemIntegration(); }
  if (view === 'bookmarks') renderBookmarks();
  if (view === 'tabs') renderTabList();
  if (view === 'plugins') { loadPlugins(); loadBrowserExtensions(); }
  if (view === 'profiles') { loadProfiles(); loadVault(); }
  if (view === 'transfer') {
    refreshMigrationSources();
    refreshPasswordAccounts();
  }
  if (view === 'about') {
    $('version').textContent = state.meta?.version ?? '';
    $('data-dir').textContent = state.meta?.dataDir ?? '';
    $('engine-name').textContent = isWindows ? 'WebView2 (Chromium)' : 'WebKit';
    loadSupportReport();
  }
  setLayer();
  panelViewMotion?.cancel();
  if (switching && liquidGlass.animated()) {
    panelViewMotion = $('view-' + view).animate(
      [{ opacity: .48, transform: 'translateY(5px)' }, { opacity: 1, transform: 'none' }],
      { duration: 205, easing: 'cubic-bezier(.22,.72,.24,1)' });
  }
  if (opening) {
    run('focus_chrome').then(() => {
      if (currentPanel === view && !groupEditor.open) $('panel-close').focus({ preventScroll: true });
    });
  }
}

function collectionItem(item, open, onClose, closeLabel, isTab = false) {
  const row = document.createElement('div');
  row.className = 'item';
  const link = toText('button', 'item-text', '');
  link.type = 'button';
  link.title = item.title || displayUrl(item.url);
  const subtitle = item.folder?.length ? item.folder.join(' / ') + ' · ' + item.url
    : item.group ? (item.group.name || 'Группа') + ' · ' + displayUrl(item.url) : displayUrl(item.url);
  link.append(toText('strong', 'item-title', item.title), toText('span', 'item-subtitle', subtitle));
  link.addEventListener('click', open);
  row.append(favicon(item.url, item.title, isTab ? item : null, isTab ? null : item), link,
    button(closeLabel, isTab ? 'close' : 'trash', isTab ? 'icon-button' : 'icon-button action-danger', onClose));
  return row;
}
function renderTabList() {
  const q = $('tab-filter').value.trim().toLocaleLowerCase();
  const tabs = state.tabs.filter(tab => !q || (tab.title + ' ' + tab.url).toLocaleLowerCase().includes(q));
  $('tab-filter-empty').hidden = tabs.length > 0;
  $('tab-items').replaceChildren(...tabs.map((tab) => {
    const row = collectionItem(tab, () => selectTab(tab.id), () => closeTab(tab.id), 'Закрыть вкладку', true);
    row.classList.toggle('active', tab.id === state.activeTabId);
    if (tab.id === state.activeTabId) {
      row.querySelector('.item-text').setAttribute('aria-current', 'true');
      const current = toText('span', 'tab-list-current', 'Текущая');
      current.setAttribute('aria-hidden', 'true');
      row.lastElementChild.before(current);
    }
    const group = button('Группа вкладок', 'group', 'icon-button', () => openGroupEditor(tab));
    group.disabled = Boolean(tab.pinned);
    group.dataset.editGroup = tab.id;
    row.lastElementChild.before(group);
    return row;
  }));
  const closed = (state.recentlyClosed ?? []).filter(tab => !q || (tab.title + ' ' + tab.url).toLocaleLowerCase().includes(q));
  $('closed-tab-section').hidden = !closed.length;
  $('closed-tab-items').replaceChildren(...closed.map(tab => {
    const row = toText('div', 'item', '');
    const restore = toText('button', 'item-text', '');
    restore.type = 'button';
    restore.append(toText('strong', 'item-title', tab.title),
      toText('span', 'item-subtitle', displayUrl(tab.url)));
    restore.addEventListener('click', async () => {
      if (await run('reopen_tab', { id: tab.id })) dismissLayer();
    });
    const glyph = toText('span', 'favicon', '');
    glyph.append(icon('restore'));
    row.append(glyph, restore);
    return row;
  }));
}
$('tab-filter').addEventListener('input', renderTabList);

let groupingTab;
let groupReturnFocus;
function openGroupEditor(tab, anchor) {
  if (groupEditor.open) return;
  groupingTab = tab;
  groupReturnFocus = anchor;
  const select = $('tab-group-select');
  select.replaceChildren(new Option('Без группы', ''), new Option('Новая группа', 'new'));
  const groups = new Map();
  for (const item of state.tabs) {
    if (item.group && item.private === tab.private) groups.set(item.group.id, item.group);
  }
  for (const group of groups.values()) select.add(new Option(group.name || 'Группа', 'group:' + group.id));
  select.value = tab.group ? 'group:' + tab.group.id : 'new';
  updateGroupEditor();
  $('tab-group-error').hidden = true;
  groupEditor.showModal();
  setLayer();
}
function updateGroupEditor() {
  const target = $('tab-group-select').value;
  const editing = groupingTab?.group && target === 'group:' + groupingTab.group.id;
  const name = $('tab-group-name');
  $('tab-group-name-row').hidden = !(target === 'new' || editing);
  name.required = !$('tab-group-name-row').hidden;
  name.value = editing ? groupingTab.group.name : '';
}
$('tab-group-select').addEventListener('change', updateGroupEditor);
$('tab-group-cancel').addEventListener('click', () => groupEditor.close());
groupEditor.addEventListener('cancel', e => {
  if ($('tab-group-save').disabled) e.preventDefault();
});
groupEditor.addEventListener('close', () => {
  const previous = $('tab-items').querySelector('[data-edit-group="' + groupingTab?.id + '"]');
  const origin = groupReturnFocus?.getClientRects().length ? groupReturnFocus : previous;
  (origin ?? (panel.hidden ? $('menu-button') : $('panel-close'))).focus({ preventScroll: true });
  groupingTab = undefined;
  groupReturnFocus = undefined;
  setLayer();
});
groupEditor.querySelector('form').addEventListener('submit', async e => {
  e.preventDefault();
  const save = $('tab-group-save');
  if (!groupingTab || save.disabled) return;
  const value = $('tab-group-select').value;
  const name = $('tab-group-name').value;
  const edit = !value ? { action: 'remove' }
    : value === 'new' ? { action: 'create', name }
    : value === 'group:' + groupingTab.group?.id ? { action: 'rename', name }
    : { action: 'join', id: value.slice(6) };
  const error = $('tab-group-error');
  error.hidden = true;
  save.disabled = $('tab-group-cancel').disabled = true;
  try {
    await core.invoke('edit_tab_group', { id: groupingTab.id, edit });
    await resync();
    groupEditor.close();
  } catch (problem) {
    error.textContent = String(problem?.message ?? problem);
    error.hidden = false;
  } finally {
    save.disabled = $('tab-group-cancel').disabled = false;
  }
});
function renderBookmarks() {
  const focused = document.activeElement;
  const editing = focused?.dataset.bookmarkEdit;
  const gripping = focused?.closest('.bookmark-grip')?.closest('.item')?.dataset.bookmarkId;
  const query = $('bookmark-filter').value.trim().toLocaleLowerCase('ru');
  const scope = $('bookmark-scope').value;
  const bookmarks = state.bookmarks.filter(b =>
    (scope !== 'bar' || b.on_bar !== false) && (scope !== 'folders' || b.folder?.length) &&
    [b.title, b.url, ...(b.folder ?? [])].join(' ').toLocaleLowerCase('ru').includes(query));
  $('bookmark-summary').textContent = `Показано ${bookmarks.length} из ${state.bookmarks.length}`;
  updateBookmarkAdd();
  const rows = bookmarks.map(b => {
    const row = collectionItem(b, () => navigate(b.url), async () => {
      if (await confirmAction('Удалить закладку?', b.title, 'Удалить', 'danger')) {
        await run('remove_bookmark_by_id', { id: b.id });
      }
    }, 'Удалить закладку');
    row.dataset.bookmarkId = row.dataset.reorderId = b.id;
    const grip = button('Переместить закладку', 'grip', 'icon-button bookmark-grip', () => {});
    grip.setAttribute('aria-keyshortcuts', 'Alt+ArrowUp Alt+ArrowDown');
    grip.title = 'Перетащите, чтобы изменить порядок (Alt+↑ / Alt+↓)';
    row.prepend(grip);
    if (b.on_bar !== false) row.lastElementChild.before(toText('span', 'item-badge', 'На панели'));
    const edit = button('Изменить закладку', 'edit', 'icon-button', () => openBookmarkEditor(b));
    edit.dataset.bookmarkEdit = b.id;
    row.lastElementChild.before(edit);
    return row;
  });
  $('bookmarks').replaceChildren(...(rows.length ? rows : [toText('p', 'collection-empty', query || scope !== 'all' ? 'Подходящих закладок нет.' : 'Добавьте текущую страницу или нажмите звёздочку в адресной строке.')]));
  if (editing) focusBookmarkEditorButton(editing);
  if (gripping) $('bookmarks').querySelector('[data-bookmark-id="' + gripping + '"] .bookmark-grip')?.focus();
}
$('bookmark-filter').addEventListener('input', renderBookmarks);
$('bookmark-scope').addEventListener('change', renderBookmarks);
function updateBookmarkAdd() {
  const add = $('bookmark-add-current');
  add.disabled = !state.canBookmark || state.bookmarked;
  add.title = state.bookmarked ? 'Страница уже в закладках' : !state.canBookmark ? 'На этой странице закладку добавить нельзя' : 'Добавить открытую страницу';
}
$('bookmark-add-current').addEventListener('click', async () => {
  if (!state.canBookmark || state.bookmarked) return;
  $('bookmark-add-current').disabled = true;
  await toggleBookmark();
  await resync();
  updateBookmarkAdd();
});

async function moveBookmark(id, before, bar = false) {
  if (await run('move_bookmark', { id, before: before ?? null, bar })) {
    await resync();
  }
}
installReorder($('bookmarks'), {
  axis: 'y', viewport: $('panel-body'), handle: target => target.closest('.bookmark-grip'),
  move: (row, target, after) => {
    const id = Number(row.dataset.reorderId);
    const index = state.bookmarks.findIndex(item => item.id === Number(target.dataset.reorderId));
    if (index >= 0) moveBookmark(id, state.bookmarks[index + Number(after)]?.id);
  }
});

let editingBookmark;
let bookmarkEditAnchor;
function openBookmarkEditor(bookmark, anchor) {
  editingBookmark = bookmark;
  bookmarkEditAnchor = anchor;
  $('bookmark-title').value = bookmark.title;
  $('bookmark-path').value = (bookmark.folder ?? []).join('\n');
  $('bookmark-on-bar').checked = bookmark.on_bar !== false;
  $('bookmark-folder-scope').hidden = !bookmark.folder?.length;
  $('bookmark-whole-folder').checked = false;
  $('bookmark-edit-error').hidden = true;
  bookmarkEditor.showModal();
  setLayer();
}
function focusBookmarkEditorButton(id) {
  const edit = $('bookmarks').querySelector('[data-bookmark-edit="' + id + '"]');
  (edit ?? $('bookmark-filter')).focus({ preventScroll: true });
}
$('bookmark-edit-cancel').addEventListener('click', () => bookmarkEditor.close());
bookmarkEditor.addEventListener('cancel', e => {
  if ($('bookmark-edit-save').disabled) e.preventDefault();
});
bookmarkEditor.addEventListener('close', () => {
  const anchor = bookmarkEditAnchor;
  if (editingBookmark && currentPanel === 'bookmarks') focusBookmarkEditorButton(editingBookmark.id);
  editingBookmark = undefined;
  bookmarkEditAnchor = undefined;
  setLayer();
  if (anchor) queueMicrotask(() => (anchor.isConnected ? anchor : $('bookmark-library')).focus({ preventScroll: true }));
});
bookmarkEditor.querySelector('form').addEventListener('submit', async e => {
  e.preventDefault();
  const save = $('bookmark-edit-save');
  if (save.disabled || !editingBookmark) return;
  const path = $('bookmark-path');
  const original = editingBookmark.folder ?? [];
  const folder = path.value === original.join('\n').replace(/\r\n?/g, '\n')
    ? original : path.value.split('\n').map(name => name.trim()).filter(Boolean);
  const error = $('bookmark-edit-error');
  error.hidden = true;
  save.disabled = $('bookmark-edit-cancel').disabled = true;
  try {
    await core.invoke('edit_bookmark', {
      id: editingBookmark.id, title: $('bookmark-title').value, folder,
      wholeFolder: $('bookmark-whole-folder').checked, onBar: $('bookmark-on-bar').checked
    });
    await resync();
    bookmarkEditor.close();
  } catch (problem) {
    error.textContent = String(problem?.message ?? problem);
    error.hidden = false;
  } finally {
    save.disabled = $('bookmark-edit-cancel').disabled = false;
  }
});

function alignPopup(popup, left) {
  popup.style.left = Math.max(8, Math.min(left, innerWidth - popup.offsetWidth - 8)) + 'px';
}
function alignToolbarPopup(popup, trigger) {
  const anchor = trigger.getBoundingClientRect();
  if (!anchor.width) {
    popup.style.removeProperty('left');
    popup.style.removeProperty('right');
    return;
  }
  popup.style.right = 'auto';
  alignPopup(popup, anchor.right - popup.offsetWidth);
}
function closeBookmarkMenu() {
  bookmarkAnchor?.setAttribute('aria-expanded', 'false');
  bookmarkAnchor = undefined;
  bookmarkMenu.hidden = true;
}
function bookmarkButton(item) {
  const node = toText('button', 'bookmark-chip', '');
  node.type = 'button';
  node.title = item.title + ' · ' + item.url;
  node.append(favicon(item.url, item.title, null, item), toText('span', 'bookmark-label', item.title));
  node.addEventListener('click', () => navigate(item.url));
  node.addEventListener('auxclick', e => {
    if (e.button === 1) run('add_tab', { url: item.url, private: state.private });
  });
  node.addEventListener('contextmenu', e => {
    e.preventDefault();
    const anchor = bookmarkAnchor ?? node;
    closeLayer();
    openBookmarkEditor(item, anchor);
  });
  return node;
}
function bookmarkFolderRows(items, depth, back) {
  const nodes = document.createDocumentFragment();
  const folders = new Map();
  if (back) {
    const previous = button('Назад', 'back', 'bookmark-chip', back);
    previous.append(toText('span', 'bookmark-label', 'Назад'));
    nodes.append(previous);
  }
  for (const item of items) {
    const name = item.folder?.[depth];
    if (!name) {
      nodes.append(bookmarkButton(item));
      continue;
    }
    if (folders.has(name)) {
      folders.get(name).push(item);
      continue;
    }
    const entries = [item];
    folders.set(name, entries);
    const nested = button(name, 'folder', 'bookmark-chip', () => renderBookmarkFolder(entries, depth + 1,
      () => renderBookmarkFolder(items, depth, back)));
    nested.append(toText('span', 'bookmark-label', name));
    nodes.append(nested);
  }
  return nodes;
}
function renderBookmarkFolder(items, depth, back) {
  const content = $('bookmark-menu-items');
  const rows = bookmarkFolderRows(items, depth, back);
  const label = state.bookmarked ? 'Переместить закладку сюда' : 'Добавить текущую страницу';
  const save = button(label, 'plus', 'bookmark-chip', async () => {
    const notice = await run('bookmark_in_folder', { folder: items[0].folder.slice(0, depth) });
    if (typeof notice === 'string') {
      dismissLayer();
      toast(notice);
    }
  });
  save.disabled = !state.canBookmark;
  save.append(toText('span', 'bookmark-label', label));
  const folder = items[0].folder.slice(0, depth).join(' / ');
  content.replaceChildren(contextHeading('folder', 'Папка закладок', folder), rows, save);
  content.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
}
function renderBookmarkStrip() {
  bookmarkTheme = root.dataset.theme;
  if (!bookmarkMenu.hidden) {
    closeBookmarkMenu();
    setLayer();
  }
  const children = document.createDocumentFragment();
  const folders = new Map();
  for (const item of state.bookmarks) {
    if (item.on_bar === false) continue;
    const name = item.folder?.[0];
    if (!name) {
      const chip = bookmarkButton(item);
      chip.dataset.reorderId = item.id;
      chip.setAttribute('aria-keyshortcuts', 'Alt+ArrowLeft Alt+ArrowRight');
      children.append(chip);
      continue;
    }
    if (folders.has(name)) {
      folders.get(name).push(item);
      continue;
    }
    const items = [item];
    folders.set(name, items);
    const folder = button(name, 'folder', 'bookmark-chip', () => {
      const reopens = bookmarkMenu.hidden || bookmarkAnchor !== folder;
      closeLayer();
      if (reopens) {
        bookmarkAnchor = folder;
        folder.setAttribute('aria-expanded', 'true');
        bookmarkMenu.hidden = false;
        renderBookmarkFolder(items, 1);
        alignPopup(bookmarkMenu, folder.getBoundingClientRect().left);
      }
      setLayer();
    });
    folder.setAttribute('aria-expanded', 'false');
    folder.dataset.reorderId = item.id;
    folder.setAttribute('aria-keyshortcuts', 'Alt+ArrowLeft Alt+ArrowRight');
    folder.setAttribute('aria-controls', 'bookmark-menu');
    folder.append(toText('span', 'bookmark-label', name));
    children.append(folder);
  }
  $('bookmark-strip').replaceChildren(children);
}
installReorder($('bookmark-strip'), {
  axis: 'x', handle: target => target.closest('.bookmark-chip'),
  move: async (row, target, after, keyboard) => {
    const id = Number(row.dataset.reorderId);
    const next = after ? target.nextElementSibling : target;
    if (next === row) return;
    await moveBookmark(id, next ? Number(next.dataset.reorderId) : null, true);
    if (keyboard) $('bookmark-strip').querySelector('[data-reorder-id="' + id + '"]')?.focus();
  }
});
$('bookmark-library').addEventListener('click', () => openPanel('bookmarks'));
$('bookmark-strip').addEventListener('scroll', () => {
  if (!bookmarkAnchor) return;
  const strip = $('bookmark-strip').getBoundingClientRect();
  const anchor = bookmarkAnchor.getBoundingClientRect();
  if (anchor.right <= strip.left || anchor.left >= strip.right) dismissLayer();
  else alignPopup(bookmarkMenu, Math.max(strip.left, anchor.left));
});

async function loadPlugins() {
  const records = await run('plugins_list');
  if (!Array.isArray(records)) return;
  $('plugins').replaceChildren(...records.map((record) => {
    const { manifest, enabled } = record;
    const row = document.createElement('article');
    row.className = 'item plugin';
    const text = document.createElement('div');
    text.className = 'item-text';
    const edit = toText('button', 'pill', 'Редактировать код');
    edit.type = 'button';
    edit.addEventListener('click', async () => {
      const code = await run('plugin_get_code', { id: manifest.id });
      if (!code) return;
      editorId = manifest.id;
      $('plugin-name').textContent = manifest.name;
      $('plugin-css').value = code[0];
      $('plugin-js').value = code[1];
      $('plugin-hosts').value = (record.hosts ?? []).join(', ');
      $('plugin-use-site').hidden = !currentPluginHost();
      $('plugin-editor').hidden = false;
      $('plugin-editor').scrollIntoView({ block: 'nearest' });
    });
    text.append(toText('strong', 'item-title', manifest.name), toText('span', 'item-subtitle', manifest.description), edit);
    const toggle = document.createElement('input');
    toggle.className = 'switch';
    toggle.type = 'checkbox';
    toggle.checked = enabled;
    toggle.setAttribute('aria-label', manifest.name);
    toggle.addEventListener('change', async () => {
      toggle.disabled = true;
      if (await run('plugin_set_enabled', { id: manifest.id, enabled: toggle.checked })) {
        toast('Обновите нужную вкладку, чтобы применить изменения');
      } else {
        toggle.checked = !toggle.checked;
      }
      toggle.disabled = false;
    });
    row.append(text, toggle);
    return row;
  }));
}
$('plugins-refresh').addEventListener('click', loadPlugins);
$('plugins-folder').addEventListener('click', () => run('plugins_open_folder'));
function currentPluginHost() {
  if (state.private || internalPath(state.currentUrl) !== null) return '';
  try {
    const url = new URL(state.currentUrl);
    return ['http:', 'https:'].includes(url.protocol) && !url.hostname.includes(':')
      ? url.hostname.replace(/\.$/, '') : '';
  } catch {
    return '';
  }
}
$('plugin-use-site').addEventListener('click', () => {
  const host = currentPluginHost();
  if (!host) return;
  const input = $('plugin-hosts');
  const hosts = new Set(input.value.split(/[,;\s]+/u).filter(Boolean));
  hosts.add(host);
  input.value = [...hosts].join(', ');
  input.focus();
});
$('plugin-save').addEventListener('click', async () => {
  if (await run('plugin_set_code', { id: editorId, css: $('plugin-css').value, js: $('plugin-js').value, hosts: $('plugin-hosts').value })) {
    toast('Код сохранён. Обновите нужную вкладку');
  }
});

function confirmAction(title, explanation, label, tone = 'primary') {
  if (confirmDialog.open) return Promise.resolve(false);
  $('confirm-title').textContent = title;
  $('confirm-text').textContent = explanation;
  $('confirm-action').textContent = label;
  $('confirm-action').classList.toggle('danger', tone === 'danger');
  $('confirm-action').classList.toggle('action-primary', tone !== 'danger');
  confirmDialog.returnValue = '';
  return new Promise((resolve) => {
    confirmDialog.addEventListener('close', () => {
      setLayer();
      resolve(confirmDialog.returnValue === 'accept');
    }, { once: true });
    confirmDialog.showModal();
    setLayer();
  });
}
$('export').addEventListener('click', async () => {
  const data = await run('export_data');
  if (!data) return;
  $('data-io').value = data;
  if (fileExportUrl) URL.revokeObjectURL(fileExportUrl);
  fileExportUrl = URL.createObjectURL(new Blob([data], { type: 'application/json' }));
  const download = document.createElement('a');
  download.href = fileExportUrl;
  const date = new Intl.DateTimeFormat('sv-SE', { dateStyle: 'short' }).format(new Date());
  download.download = `aurora-backup-${date}.json`;
  download.click();
});
$('choose-import').addEventListener('click', () => $('import-file').click());
$('import-file').addEventListener('change', async (e) => {
  const file = e.currentTarget.files[0];
  e.currentTarget.value = '';
  if (!file) return;
  if (file.size > 8 * 1024 * 1024) return toast('Допустимый размер файла — до 8 МБ');
  try {
    $('data-io').value = await file.text();
    $('backup-file-status').textContent = `Выбран файл «${file.name}». Нажмите «Восстановить из копии», чтобы проверить его содержимое.`;
    $('backup-file-status').hidden = false;
  } catch { toast('Не удалось прочитать файл'); }
});
$('import').addEventListener('click', async () => {
  const payload = $('data-io').value.trim();
  if (!payload) return toast('Откройте файл или вставьте JSON');
  let data;
  try { data = JSON.parse(payload); } catch { return toast('Не удалось прочитать JSON'); }
  const changes = [];
  if (data?.settings) changes.push('Настройки из файла заменят текущие.');
  if (Array.isArray(data?.bookmarks)) changes.push(`Будут заменены закладки (записей в файле: ${data.bookmarks.length}).`);
  if (Array.isArray(data?.tabs)) changes.push(`Будут добавлены вкладки с учётом уже открытых (записей в файле: ${data.tabs.length}).`);
  if (!changes.length) return toast('В файле нет данных Aurora');
  if (!await confirmAction('Импортировать данные?', changes.join(' '), 'Импортировать')) return;
  await settingsQueue;
  const result = await run('import_data', { payload });
  if (result) {
    await resync();
    toast(result);
  }
});
$('clear').addEventListener('click', async () => {
  if (await confirmAction('Очистить историю?', 'Из списка будут удалены все посещения.', 'Очистить', 'danger') && await run('history_clear')) {
    toast('История очищена');
  }
});

const cleanupFields = ['cookies', 'storage', 'cache'];
const cleanupButton = $('cleanup-site-data');
let cleaningProfile = false;
function updateCleanup() {
  cleanupButton.disabled = cleaningProfile || !cleanupFields.some(key => $('cleanup-' + key).checked);
}
$('profile-data-cleanup').hidden = !isWindows;
for (const key of cleanupFields) $('cleanup-' + key).addEventListener('change', updateCleanup);
cleanupButton.addEventListener('click', async () => {
  if (cleaningProfile) return;
  const fields = Object.fromEntries(cleanupFields.map(key => [key, $('cleanup-' + key).checked]));
  const names = cleanupFields.filter(key => fields[key]).map(key => $('cleanup-' + key).parentElement.textContent.trim());
  if (!names.length) return;
  const details = 'За всё время: ' + names.join(', ') + '.'
    + (fields.cookies || fields.storage ? ' На некоторых сайтах потребуется войти заново.' : '');
  if (!await confirmAction('Очистить данные профиля?', details, 'Очистить', 'danger')) return;
  cleaningProfile = true;
  updateCleanup();
  if (await run('clear_profile_site_data', fields)) {
    for (const key of cleanupFields) if (fields[key]) $('cleanup-' + key).checked = false;
    toast('Выбранные данные очищены');
  }
  cleaningProfile = false;
  updateCleanup();
});

async function toggleBookmark() {
  const bookmarked = await run('toggle_bookmark');
  if (bookmarked !== null) toast(bookmarked ? 'Закладка добавлена' : 'Закладка удалена');
}
async function windowAction(action) {
  await run('window_ctl', { action });
  syncWindow();
}
async function syncWindow() {
  const result = await run('window_state');
  if (!result) return;
  const glyph = result.maximized ? 'restore' : 'square';
  for (const maximize of document.querySelectorAll('[data-window="maximize"]')) {
    if (maximize.dataset.icon === glyph) continue;
    maximize.dataset.icon = glyph;
    maximize.replaceChildren(icon(glyph));
    maximize.title = result.maximized ? 'Восстановить размер окна' : 'Развернуть';
  }
}
function dispatch(action) {
  if (!welcome.hidden) return;
  if (siteDialog().open) return;
  if (action === 'address') return focusAddress();
  if (action === 'find') return openFind();
  if (action === 'newtab') return newTab();
  if (action === 'private') return newTab(true);
  if (action === 'close') return closeTab(state.activeTabId);
  if (action === 'reopen') { closeLayer(); return run('reopen_tab', { id: null }); }
  if (action === 'bookmark') return toggleBookmark();
  if (action === 'history') return navigate('aurora://history');
  if (action === 'fullscreen') { closeLayer(); return windowAction(action); }
  if (action === 'settings') return currentPanel === 'settings' ? dismissLayer() : openPanel(action);
  if (action === 'tab-list') return openPanel('tabs');
  if (action === 'bookmarks') return openPanel(action);
  if (action === 'transfer') return openPanel(action);
  if (action === 'profiles') return openPanel(action);
  if (action === 'feedback') return openPanel('about');
  if (action === 'downloads') return toggleDownloads();
  if (action === 'next-tab' || action === 'previous-tab') return cycle(action === 'next-tab' ? 1 : -1);
  if (action.startsWith('tab-')) {
    const index = Number(action.slice(4)) - 1;
    const target = index === 8 ? state.tabs.at(-1) : state.tabs[index];
    if (target) return selectTab(target.id);
    return;
  }
  if (!action.startsWith('zoom-')) closeLayer();
  if (action === 'reload') return reloadWithTransition();
  return run('tab_action', { action });
}

$('menu-button').addEventListener('click', () => {
  const opening = menu.hidden;
  closeLayer();
  menu.hidden = !opening;
  setLayer();
  if (opening) {
    menu.querySelector('.menu-items').scrollTop = 0;
    menu.querySelector('[data-command="newtab"]').focus({ preventScroll: true });
  }
});
$('main-menu-close').addEventListener('click', dismissLayer);
$('newtab').addEventListener('click', () => newTab());
$('brand').addEventListener('click', () => dispatch('home'));
$('bookmark').addEventListener('click', toggleBookmark);
$('tab-list').addEventListener('click', () => openPanel('tabs'));
$('panel-close').addEventListener('click', dismissLayer);
$('downloads-close').addEventListener('click', dismissLayer);
$('extensions-button').hidden = !isWindows;
$('extensions-button').addEventListener('click', toggleExtensions);
$('extensions-close').addEventListener('click', dismissLayer);
$('downloads-folder').addEventListener('click', () => run('open_downloads_folder'));
backdrop.addEventListener('click', dismissLayer);
panel.addEventListener('click', (e) => { if (e.target === panel) dismissLayer(); });
let pageWheel;
document.addEventListener('wheel', (e) => {
  if (!isWindows || !state.activeTabId || e.defaultPrevented || !e.cancelable) return;
  const outside = e.target === backdrop || e.target === panel || e.target === document.body || e.target === root;
  if (!outside || !sentOverlay || !welcome.hidden || document.querySelector('dialog[open]')) return;
  if (e.clientY < chrome.getBoundingClientRect().bottom || (!e.deltaX && !e.deltaY)) return;
  e.preventDefault();
  const unit = e.deltaMode === WheelEvent.DOM_DELTA_LINE ? 40
    : e.deltaMode === WheelEvent.DOM_DELTA_PAGE ? window.innerHeight - chrome.offsetHeight : 1;
  const modifiers = Number(e.altKey) | Number(e.ctrlKey) * 2 | Number(e.metaKey) * 4 | Number(e.shiftKey) * 8;
  const id = state.activeTabId;
  function flush() {
    const pending = pageWheel;
    pageWheel = null;
    if (pending && pending.id === state.activeTabId) {
      core.invoke('scroll_page_under_chrome', pending).then(() => {
        if (pending.id === state.activeTabId) liquidGlass.pageMoved(glassPage().key);
      }, () => {});
    }
  }
  if (pageWheel && (pageWheel.id !== id || pageWheel.wheel.modifiers !== modifiers
      || Math.abs(pageWheel.wheel.x - e.clientX) + Math.abs(pageWheel.wheel.y - e.clientY) > 12)) {
    flush();
  }
  if (!pageWheel) {
    pageWheel = { id, wheel: { x: e.clientX, y: e.clientY, dx: 0, dy: 0, modifiers } };
    requestAnimationFrame(flush);
  }
  pageWheel.wheel.dx += e.deltaX * unit;
  pageWheel.wheel.dy += e.deltaY * unit;
}, { passive: false });
document.addEventListener('click', (e) => {
  const item = e.target.closest('button');
  if (!item || item.disabled) return;
  if (item.dataset.view) openPanel(item.dataset.view);
  if (item.dataset.action) dispatch(item.dataset.action);
  if (item.dataset.command) dispatch(item.dataset.command);
  if (item.dataset.window) windowAction(item.dataset.window);
});
chrome.addEventListener('pointerdown', (e) => {
  if (e.button !== 0) return;
  if (barContexts.some(popup => !popup.hidden) || !addressContext.hidden || !pageMenu().hidden ||
      (!siteControls().hidden && !e.target.closest('#site-icon')) ||
      (!menu.hidden && !e.target.closest('#menu-button')) ||
      (!downloads.hidden && !e.target.closest('#downloads-button')) ||
      (!extensions.hidden && !e.target.closest('#extensions-button')) ||
      (!updatePanel.hidden && !e.target.closest('#update-button')) ||
      (!bookmarkMenu.hidden && !e.target.closest('[aria-controls="bookmark-menu"]'))) {
    closeLayer();
  }
  if (!e.target.closest('[data-drag], .toolbar')) return;
  if (e.target.closest('button, input, form, .tab, #compact-window-slot')) return;
  if (e.detail === 2) windowAction('maximize');
  else run('win_drag');
});
document.addEventListener('keydown', (e) => {
  if (!welcome.hidden) return;
  if (confirmDialog.open || bookmarkEditor.open || groupEditor.open || siteDialog().open) return;
  if (e.key === 'Escape') {
    if (!findPanel().hidden) closeFind(true);
    else if (!addressContext.hidden) restoreAddressEdit();
    else if ([bookmarkMenu, ...barContexts, siteControls(), pageMenu(), suggest, panel, menu, downloads, extensions, updatePanel].some(layer => !layer.hidden)) dismissLayer();
    else if (document.activeElement === address) address.blur();
    return;
  }
  const ctrl = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  let action;
  if (ctrl && !e.altKey) {
    action = {
      l: 'address', t: e.shiftKey ? 'reopen' : 'newtab', w: 'close', r: 'reload', d: 'bookmark', h: 'history',
      p: !e.shiftKey ? 'print' : undefined,
      n: e.shiftKey ? 'private' : undefined,
      j: 'downloads', f: isWindows ? 'find' : undefined, ',': 'settings', tab: e.shiftKey ? 'previous-tab' : 'next-tab',
      '+': 'zoom-in', '=': 'zoom-in', '-': 'zoom-out', '0': 'zoom-reset',
      i: e.shiftKey ? 'devtools' : undefined,
    }[key];
    if (/^[1-9]$/.test(key)) action = 'tab-' + key;
  } else if (e.altKey) {
    action = { d: 'address', arrowleft: 'back', arrowright: 'forward' }[key];
  } else {
    action = { f5: 'reload', f11: 'fullscreen', f12: 'devtools' }[key];
  }
  if (action) {
    e.preventDefault();
    if (!e.repeat) dispatch(action);
    return;
  }
  if (key === 'tab' && currentPanel) {
    const buttons = Array.from(panel.querySelectorAll('button, input, select, textarea'))
      .filter((node) => !node.disabled && node.getClientRects().length);
    const from = e.shiftKey ? buttons[0] : buttons.at(-1);
    if (document.activeElement === from) {
      e.preventDefault();
      (e.shiftKey ? buttons.at(-1) : buttons[0])?.focus();
    }
  }
});

window.addEventListener('focus', () => {
  syncWindow();
  if (currentPanel === 'settings') loadSystemIntegration();
});
let chromeWidth = window.innerWidth;
function refreshGlassViewport() {
  liquidGlass.setPage(glassPage().key);
  if (currentOverlay) setLayer();
}
window.addEventListener('resize', () => {
  positionSiteDialog();
  positionPageMenu();
  if (window.innerWidth === chromeWidth) return;
  chromeWidth = window.innerWidth;
  if (barContexts.some(popup => !popup.hidden)) closeLayer();
  if (suggestionRows.length) hideSuggestions();
  if (bookmarkAnchor) alignPopup(bookmarkMenu, bookmarkAnchor.getBoundingClientRect().left);
  refreshGlassViewport();
});
async function init() {
  if (!core || !event) return toast('Не удалось подключиться к ядру Aurora');
  bindSiteUi();
  bindFind();
  $('find-menu').hidden = !isWindows;
  try {
    await Promise.all([
      event.listen('au://state', scheduleSync),
      event.listen('au://notice', (e) => toast(e.payload)),
      event.listen('au://downloads', refreshDownloads),
      event.listen('au://viewport', () => {
        closeTabPreview();
        clearReloadFrame();
        viewportRevision++;
        refreshGlassViewport();
      }),
      event.listen('au://shortcut', (e) => dispatch(e.payload)),
      event.listen('au://site-ui', refreshSiteRequest),
      event.listen('au://find', e => updateFindStatus(e.payload)),
      event.listen('au://store-install', ({ payload: [tab, id] }) => installFromStore(id, tab)),
    ]);
  } catch (error) {
    toast(error);
  }
  await resync();
  if (state.meta?.recoveryNotices?.length) {
    toast(state.meta.recoveryNotices.join(' · '));
  }
  syncWindow();
  if (state.meta?.welcome) startWelcome();
  else {
    if (isWindows && state.settings?.optical_glass !== false) liquidGlass.warm();
    refreshSiteRequest();
    startUpdateUi();
  }
}
init();
