'use strict';

const autostartControl = $('system-autostart');
const defaultBrowserButton = $('default-browser-choose');
const defaultBrowserStatus = $('default-browser-status');
let systemRequest = 0;
let changingAutostart = false;
let configuredAutostart = false;
$('system-settings').hidden = !isWindows;

async function loadSystemIntegration() {
  if (!isWindows || changingAutostart) return;
  const request = ++systemRequest;
  const status = await run('system_integration');
  if (request !== systemRequest) return;
  if (!status) {
    defaultBrowserStatus.textContent = 'Статус Windows недоступен';
    defaultBrowserStatus.dataset.ready = 'false';
    return;
  }
  configuredAutostart = Boolean(status.autostart);
  autostartControl.checked = configuredAutostart;
  autostartControl.disabled = false;
  defaultBrowserStatus.dataset.ready = String(status.default_browser);
  defaultBrowserStatus.textContent = status.default_browser
    ? 'Aurora открывает веб-ссылки'
    : 'Выберите Aurora в настройках Windows';
  defaultBrowserButton.textContent = status.default_browser ? 'Настройки Windows' : 'Назначить';
  defaultBrowserButton.classList.toggle('action-primary', !status.default_browser);
}

autostartControl.addEventListener('change', async () => {
  changingAutostart = true;
  systemRequest++;
  autostartControl.disabled = true;
  const enabled = autostartControl.checked;
  if (await run('set_autostart', { enabled })) configuredAutostart = enabled;
  autostartControl.checked = configuredAutostart;
  autostartControl.disabled = false;
  changingAutostart = false;
});
defaultBrowserButton.addEventListener('click', async () => {
  defaultBrowserButton.disabled = true;
  await run('default_browser_settings');
  defaultBrowserButton.disabled = false;
});

function submitForm(form, action) {
  form.addEventListener('submit', async event => {
    event.preventDefault();
    const submit = form.querySelector('button[type="submit"]');
    if (submit.disabled) return;
    submit.disabled = true;
    try { await action(); }
    finally { submit.disabled = false; }
  });
}

async function loadProfiles() {
  const info = await run('profiles_list');
  if (!info) return;
  $('profile-list').replaceChildren(...info.profiles.map(profile => {
    const row = toText('div', 'item profile-item', '');
    const marker = toText('span', 'surface-symbol', '');
    marker.append(icon('account'));
    row.append(marker, toText('strong', 'item-text item-title', profile.name));
    if (profile.id === info.current) {
      row.classList.add('active');
      row.append(toText('span', 'item-badge current-badge', 'Текущий профиль'));
    } else {
      const open = toText('button', 'pill', 'Открыть в новом окне');
      open.addEventListener('click', () => run('profile_open', { id: profile.id }));
      row.append(open);
    }
    return row;
  }));
}
submitForm($('profile-create'), async () => {
  if (await run('profile_create', { name: $('profile-name').value })) {
    $('profile-create').reset();
    await loadProfiles();
  }
});

let vaultRecords = [];
let vaultEditing;
function vaultAccountLabel({ username, variant }) {
  return (username || 'Без имени пользователя') + (variant ? ' · Вариант ' + variant : '');
}
function resetVaultEditor() {
  vaultEditing = undefined;
  $('vault-save').reset();
  $('vault-site').readOnly = $('vault-user').readOnly = false;
  $('vault-cancel').hidden = true;
  $('vault-form-title').textContent = 'Добавить вход';
}
function renderVault() {
  const query = $('vault-filter').value.trim().toLowerCase();
  const visible = vaultRecords.filter(({ site, username }) => site.toLowerCase().includes(query) || username.toLowerCase().includes(query));
  $('vault-list').replaceChildren(...visible.map(record => {
    const { id, site, username } = record;
    const row = toText('div', 'item', '');
    const label = toText('span', 'item-text', '');
    label.append(toText('strong', 'item-title', site), toText('small', 'item-subtitle', vaultAccountLabel(record)));
    const edit = toText('button', 'pill', 'Заменить пароль');
    edit.addEventListener('click', () => {
      vaultEditing = record;
      $('vault-site').value = site;
      $('vault-user').value = username;
      $('vault-site').readOnly = $('vault-user').readOnly = true;
      $('vault-cancel').hidden = false;
      $('vault-form-title').textContent = 'Заменить пароль';
      $('vault-secret').value = '';
      $('vault-secret').focus();
    });
    const remove = button('Удалить сохранённый вход', 'trash', 'icon-button action-danger', async () => {
      if (await confirmAction('Удалить сохранённый вход?', site + ' · ' + vaultAccountLabel(record), 'Удалить', 'danger')) {
        const records = await run('password_manage', { action: 'remove', site, username, id });
        if (Array.isArray(records)) {
          if (vaultEditing === record) resetVaultEditor();
          vaultRecords = records;
          renderVault();
        }
      }
    });
    row.append(label, edit, remove);
    return row;
  }));
  if (!visible.length) $('vault-list').append(toText('p', 'collection-empty', query ? 'Входы не найдены.' : 'Сохранённых входов пока нет.'));
}
async function loadVault() {
  if (!isWindows) return;
  resetVaultEditor();
  vaultRecords = await run('password_manage', { action: 'list', site: '', username: '' }) ?? [];
  renderVault();
}
$('vault-panel').hidden = !isWindows;
$('vault-filter').addEventListener('input', renderVault);
$('vault-cancel').addEventListener('click', () => {
  resetVaultEditor();
  $('vault-site').focus();
});
submitForm($('vault-save'), async () => {
  const data = { action: 'save', id: vaultEditing?.id, site: $('vault-site').value.trim(), username: $('vault-user').value, password: $('vault-secret').value };
  $('vault-secret').value = '';
  const records = await run('password_manage', data);
  data.password = '';
  if (Array.isArray(records)) {
    resetVaultEditor();
    vaultRecords = records;
    renderVault();
  }
});

$('browser-extension-card').hidden = !isWindows;
const extensionLoads = new WeakMap();
let extensionRecords = [];
let extensionRevision = 0;
function extensionIcon(record) {
  if (!record.icon) return null;
  const image = document.createElement('img');
  image.className = 'extension-icon';
  image.src = record.icon;
  image.alt = '';
  image.draggable = false;
  image.addEventListener('error', () => {
    const fallback = icon('extension');
    fallback.classList.add('extension-icon');
    image.replaceWith(fallback);
  }, { once: true });
  return image;
}
function renderPinnedExtensions() {
  const strip = $('pinned-extensions');
  if (state.private) {
    strip.hidden = true;
    strip.replaceChildren();
    return;
  }
  const ids = (settingsDraft ?? state.settings)?.pinned_extensions ?? [];
  strip.replaceChildren(...ids.map(id => extensionRecords.find(record => record.id === id && record.enabled)).filter(Boolean).map(record => {
    const node = button(record.name, '', 'icon-button', () => openExtension(record, node));
    const image = extensionIcon(record);
    if (image) node.replaceChildren(image);
    else node.textContent = Array.from(record.name.trim())[0]?.toUpperCase() ?? '·';
    return node;
  }));
  strip.hidden = !strip.children.length;
}
function openExtension(record, trigger = $('extensions-button')) {
  if (!record.has_popup) return openPanel('plugins');
  const { right, bottom } = trigger.getBoundingClientRect();
  const scale = window.devicePixelRatio || 1;
  closeLayer();
  return run('open_extension_popup', {
    id: record.id, anchorRight: right * scale, anchorBottom: bottom * scale
  });
}
async function loadBrowserExtensions(list = $('browser-extensions'), quick = false) {
  if (!isWindows) return;
  $('extension-store').hidden = !state.meta?.chromeStore;
  $('extension-update').hidden = !state.meta?.chromeStore;
  const request = ++extensionRevision;
  extensionLoads.set(list, request);
  const records = await run('browser_extensions', { action: 'list', value: '' });
  if (extensionLoads.get(list) !== request) return;
  if (!Array.isArray(records)) {
    list.replaceChildren(toText('p', 'muted', 'Расширения недоступны в текущем окружении WebView2.'));
    return;
  }
  if (request === extensionRevision) {
    extensionRecords = records;
    renderPinnedExtensions();
  }
  const visible = quick ? records.filter(record => record.enabled) : records;
  list.replaceChildren(...visible.map(record => {
    const row = toText('div', 'item extension-item', '');
    const label = toText('span', 'item-text', '');
    const name = toText('strong', 'item-title', record.name);
    name.title = record.name;
    const pinned = ((settingsDraft ?? state.settings)?.pinned_extensions ?? []).includes(record.id);
    label.append(name, toText('small', 'item-subtitle', record.enabled ? (pinned ? 'Закреплено на панели' : 'Включено') : 'Выключено'));
    const enabled = document.createElement('input');
    enabled.type = 'checkbox';
    enabled.className = 'switch';
    enabled.checked = record.enabled;
    enabled.dataset.extensionId = record.id;
    enabled.setAttribute('aria-label', record.name);
    enabled.addEventListener('change', async () => {
      const restoreFocus = document.activeElement === enabled;
      enabled.disabled = true;
      await run('browser_extensions', { action: 'enable', value: record.id, enabled: enabled.checked });
      await loadBrowserExtensions(list, quick);
      if (restoreFocus && document.activeElement === document.body) {
        list.querySelector('input[data-extension-id="' + CSS.escape(record.id) + '"]')?.focus();
      }
    });
    const image = extensionIcon(record);
    if (image) row.append(image);
    else {
      const marker = toText('span', 'surface-symbol', '');
      marker.append(icon('extension'));
      row.append(marker);
    }
    row.append(label);
    if (record.enabled) {
      if (record.has_popup) {
        const open = button('Открыть ' + record.name, 'external', 'pill action-primary extension-action', () => openExtension(record));
        open.append(toText('span', '', 'Открыть'));
        row.append(open);
      }
      const pin = button(pinned ? 'Открепить ' + record.name : 'Закрепить ' + record.name, 'pin', 'icon-button', () => {
        const old = (settingsDraft ?? state.settings)?.pinned_extensions ?? [];
        changeSetting('pinned_extensions', old.includes(record.id) ? old.filter(id => id !== record.id) : [...old, record.id], true);
        renderPinnedExtensions();
        loadBrowserExtensions(list, quick).then(() => {
          if (document.activeElement === document.body && !list.closest('[hidden]')) {
            list.querySelector('[data-extension-pin="' + CSS.escape(record.id) + '"]')?.focus();
          }
        });
      });
      pin.dataset.extensionPin = record.id;
      pin.setAttribute('aria-pressed', String(pinned));
      row.append(pin);
    }
    if (quick) return row;
    row.append(enabled);
    const remove = button('Удалить расширение', 'trash', 'icon-button action-danger', async () => {
      if (await confirmAction('Удалить расширение?', record.name, 'Удалить', 'danger')) {
        const removed = await run('browser_extensions', { action: 'remove', value: record.id });
        const pins = (settingsDraft ?? state.settings)?.pinned_extensions ?? [];
        if (removed && pins.includes(record.id)) {
          changeSetting('pinned_extensions', pins.filter(id => id !== record.id), true);
        }
        await loadBrowserExtensions();
      }
    });
    row.append(remove);
    return row;
  }));
  if (!visible.length) list.append(toText('p', 'collection-empty', quick ? 'Активных расширений нет. Их можно включить в управлении расширениями.' : 'Расширений пока нет. Добавьте расширение из магазина или из папки.'));
}
let pinnedExtensionRetry;
async function syncPinnedExtensions(retry = false) {
  clearTimeout(pinnedExtensionRetry);
  if (!isWindows || state.private || !state.settings?.pinned_extensions?.length) return renderPinnedExtensions();
  const revision = ++extensionRevision;
  try {
    const records = await core.invoke('browser_extensions', { action: 'list', value: '' });
    if (revision !== extensionRevision) return;
    extensionRecords = records;
  } catch {
    if (!retry && revision === extensionRevision) pinnedExtensionRetry = setTimeout(() => syncPinnedExtensions(true), 700);
  }
  renderPinnedExtensions();
}
document.addEventListener('aurora-pinned-extensions', () => syncPinnedExtensions());
event?.listen('au://extensions', () => {
  if (!extensions.hidden) loadBrowserExtensions($('extensions-quick-list'), true);
  else if (currentPanel === 'plugins') loadBrowserExtensions();
  else syncPinnedExtensions();
});
$('extension-update').addEventListener('click', async () => {
  const control = $('extension-update');
  control.disabled = true;
  try {
    const count = await run('update_store_extensions');
    if (typeof count === 'number') toast(count ? 'Обновлено расширений: ' + count : 'Подходящих обновлений нет');
    await loadBrowserExtensions();
  } finally { control.disabled = false; }
});
submitForm($('extension-install'), async () => {
  const value = $('extension-path').value.trim();
  if (!value) return;
  const accepted = await confirmAction('Добавить расширение?', 'WebView2 применит разрешения из manifest.json. Устанавливайте только знакомые расширения.', 'Добавить');
  if (!accepted) return;
  if (await run('browser_extensions', { action: 'install', value })) {
    $('extension-install').reset();
    await loadBrowserExtensions();
  }
});
$('extension-folder').addEventListener('click', async () => {
  const folder = await run('choose_extension_folder');
  if (typeof folder === 'string') $('extension-path').value = folder;
});
let storeInstalling = false;
async function installFromStore(input, tab) {
  if (storeInstalling || confirmDialog.open || (tab && (state.activeTabId !== tab || state.private))) return;
  storeInstalling = true;
  const address = state.currentUrl;
  const samePage = () => !tab || (state.activeTabId === tab && state.currentUrl === address && !state.private);
  let openedFromPage = false;
  try {
    if (tab) toast('Проверяем подпись и разрешения расширения…');
    const record = await run('inspect_store_extension', { input });
    if (!record?.id) return;
    const permissions = record.permissions.length ? record.permissions.join('\n') : 'В манифесте не указаны дополнительные разрешения.';
    let accepted = false;
    if (samePage() && !confirmDialog.open) {
      confirmDialog.setAttribute('data-store-install', '');
      try {
        const answer = confirmAction('Добавить расширение?', record.name + ' · ' + record.version + '\n\n' + permissions, 'Добавить');
        if (tab) {
          openedFromPage = true;
          await Promise.resolve();
          await syncOverlay();
          if (confirmDialog.open && samePage()) {
            await run('focus_chrome');
            if (confirmDialog.open) confirmDialog.querySelector('[autofocus]').focus({ preventScroll: true });
          }
        }
        accepted = await answer;
      } finally {
        confirmDialog.removeAttribute('data-store-install');
      }
    }
    accepted &&= samePage();
    const result = await run('install_store_extension', { id: record.id, accepted });
    if (result && accepted) {
      $('extension-store').reset();
      await loadBrowserExtensions();
      if (tab) toast('Расширение добавлено');
    }
  } finally {
    storeInstalling = false;
    if (openedFromPage && samePage()) run('activate_tab', { id: tab });
  }
}
submitForm($('extension-store'), () => installFromStore($('extension-store-input').value));
