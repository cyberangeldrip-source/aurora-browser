'use strict';

if (document.documentElement.dataset.theme === 'system') {
  const scheme = matchMedia('(prefers-color-scheme: light)');
  const applySystemTheme = () => {
    const theme = scheme.matches ? 'light' : 'dark';
    document.documentElement.dataset.theme = theme;
    for (const image of document.querySelectorAll('.site-tile img')) {
      const source = new URL(image.src);
      source.searchParams.set('theme', theme);
      image.src = source.href;
    }
  };
  applySystemTheme();
  scheme.addEventListener('change', applySystemTheme);
}

const startSearch = document.getElementById('start-search');
const protectionPanel = document.querySelector('.protection-stats');
if (protectionPanel) {
  const integer = new Intl.NumberFormat('ru');
  const decimal = new Intl.NumberFormat('ru', { maximumFractionDigits: 1 });
  let revision = 0;
  async function updateProtectionStats() {
    const current = ++revision;
    try {
      const response = await fetch('/res/protection-stats');
      if (!response.ok) return;
      const { visible, stats } = await response.json();
      if (current !== revision) return;
      protectionPanel.hidden = !visible;
      document.getElementById('protection-count').textContent = integer.format(stats.blocked);
      const unit = stats.bytes >= 1e9 ? [1e9, 'ГБ'] : stats.bytes >= 1e6 ? [1e6, 'МБ'] : stats.bytes >= 1e3 ? [1e3, 'КБ'] : [1, 'Б'];
      document.getElementById('protection-bytes').textContent = decimal.format(stats.bytes / unit[0]) + ' ' + unit[1];
      const seconds = Math.floor(stats.milliseconds / 1000);
      document.getElementById('protection-time').textContent = seconds >= 3600
        ? decimal.format(seconds / 3600) + ' ч' : seconds >= 60 ? integer.format(Math.floor(seconds / 60)) + ' мин' : integer.format(seconds) + ' с';
    } catch {}
  }
  updateProtectionStats();
  window.addEventListener('focus', updateProtectionStats);
  document.addEventListener('aurora-protection-changed', updateProtectionStats);
}
if (startSearch) {
  const query = document.getElementById('query');
  const error = document.getElementById('search-error');
  const submit = startSearch.querySelector('button');
  startSearch.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (submit.disabled || !query.value.trim()) return;
    submit.disabled = true;
    error.hidden = true;
    try {
      const url = new URL(startSearch.action);
      url.searchParams.set('q', query.value);
      const response = await fetch(url);
      if (!response.ok) throw new Error();
      const target = await response.json();
      location.assign(target.url);
    } catch {
      error.textContent = 'Не удалось начать поиск. Попробуйте ещё раз.';
      error.hidden = false;
    } finally {
      submit.disabled = false;
    }
  });
}

const shortcuts = document.querySelector('.shortcuts');
if (shortcuts) {
  let bookmarkRequest = 0;
  installReorder(shortcuts, {
    axis: 'grid', handle: target => target.closest('.shortcut'),
    move: async (row, target, after, keyboard) => {
      const next = after ? target.nextElementSibling : target;
      if (next === row) return;
      const errorMessage = document.getElementById('favorite-order-error');
      errorMessage.hidden = true;
      let status;
      try {
        const response = await fetch('/do', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ token: document.body.dataset.token, action: 'move-bookmark', id: row.dataset.reorderId,
            before: next ? Number(next.dataset.reorderId) : null })
        });
        status = response.status;
        if (!response.ok) throw new Error();
        if (keyboard) shortcuts.querySelector('[data-reorder-id="' + row.dataset.reorderId + '"]')?.focus();
      } catch {
        errorMessage.textContent = status ? `Не удалось сохранить порядок избранного (HTTP ${status}).` : 'Не удалось сохранить порядок избранного.';
        errorMessage.hidden = false;
      }
    }
  });
  document.addEventListener('aurora-bookmarks-changed', async () => {
    const request = ++bookmarkRequest;
    try {
      const response = await fetch('/home');
      if (!response.ok) return;
      const template = document.createElement('template');
      template.innerHTML = await response.text();
      const updated = template.content.querySelector('.shortcuts');
      if (updated && bookmarkRequest === request) {
        const focused = shortcuts.contains(document.activeElement) ? document.activeElement.dataset.reorderId : null;
        shortcuts.replaceChildren(...updated.childNodes);
        if (focused) shortcuts.querySelector('[data-reorder-id="' + focused + '"]')?.focus({ preventScroll: true });
      }
    } catch (error) {
      console.warn('Не удалось обновить избранное', error);
    }
  });
}

const historyList = document.getElementById('history-list');
if (historyList) {
  const time = new Intl.DateTimeFormat('ru', { hour: '2-digit', minute: '2-digit' });
  const date = new Intl.DateTimeFormat('ru', { dateStyle: 'long' });
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  const recent = new Map([[date.format(today), 'Сегодня'], [date.format(yesterday), 'Вчера']]);
  const filter = document.getElementById('history-query');
  const message = document.getElementById('history-message');
  const clear = document.getElementById('clear-history');
  const dialog = document.getElementById('clear-dialog');
  const period = document.getElementById('history-period');
  const token = document.body.dataset.token;
  let activeDate = '';
  let group;

  for (const item of [...historyList.children]) {
    const timestamp = new Date(Number(item.dataset.time) * 1000);
    if (!Number.isFinite(timestamp.valueOf())) {
      item.remove();
      continue;
    }
    const formatted = date.format(timestamp);
    if (formatted !== activeDate) {
      activeDate = formatted;
      group = document.createElement('section');
      group.className = 'history-group';
      const heading = document.createElement('h2');
      heading.textContent = recent.has(formatted) ? recent.get(formatted) + ' · ' + formatted : formatted;
      heading.append(document.createElement('span'));
      group.append(heading);
      historyList.append(group);
    }
    const timeEl = item.querySelector('time');
    timeEl.dateTime = timestamp.toISOString();
    timeEl.textContent = time.format(timestamp);
    group.append(item);
  }

  function update() {
    let hasRows = false;
    for (const block of historyList.children) {
      const count = block.childElementCount - 1;
      block.hidden = count === 0;
      block.querySelector('h2 span').textContent = count;
      hasRows ||= !block.hidden;
    }
    message.hidden = hasRows;
    message.textContent = filter.defaultValue.trim() ? 'Ничего не найдено.' : 'Здесь появятся посещённые сайты.';
  }

  async function perform(action, fields) {
    try {
      const result = await fetch('/do', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token, action, ...fields })
      });
      if (!result.ok) throw new Error();
      return true;
    } catch {
      message.hidden = false;
      message.textContent = 'Не удалось обновить историю. Повторите попытку.';
      return false;
    }
  }

  historyList.addEventListener('click', async (event) => {
    const button = event.target.closest('button[data-remove]');
    if (!button) return;
    const row = button.closest('article');
    const moveFocus = document.activeElement === button;
    button.disabled = true;
    if (await perform('remove-history', { id: button.dataset.remove })) {
      if (!document.documentElement.classList.contains('no-motion') && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
        const exit = row.animate([
          { opacity: 1, transform: 'none', height: row.offsetHeight + 'px', minHeight: 0, overflow: 'hidden' },
          { opacity: 0, transform: 'translateX(12px)', offset: .55 },
          { opacity: 0, height: '0px', paddingBlock: '0px', minHeight: 0, overflow: 'hidden' },
        ], { duration: 215, easing: 'ease-out' });
        await exit.finished.catch(() => {});
      }
      const buttons = Array.from(historyList.querySelectorAll('.delete-button'));
      const index = buttons.indexOf(button);
      const next = buttons.slice(index + 1).find(item => !item.disabled)
        ?? buttons.slice(0, index).findLast(item => !item.disabled);
      row.remove();
      update();
      if (moveFocus && document.activeElement === document.body) {
        (next ?? filter).focus();
      }
    } else {
      button.disabled = false;
    }
  });

  clear.addEventListener('click', () => {
    dialog.returnValue = '';
    period.value = 'hour';
    dialog.showModal();
  });
  dialog.addEventListener('close', async () => {
    if (dialog.returnValue !== 'clear') return;
    clear.disabled = true;
    if (!await perform('clear-history', { period: period.value })) {
      clear.disabled = false;
      return;
    }
    const url = new URL(location.href);
    url.searchParams.delete('page');
    location.replace(url.href);
  });
  update();
}
