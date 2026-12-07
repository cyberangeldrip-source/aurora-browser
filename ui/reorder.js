'use strict';

function installReorder(list, { axis, viewport = list, handle, move }) {
  const horizontal = axis === 'x';
  const grid = axis === 'grid';
  const rows = () => [...list.children].filter(row => row.dataset.reorderId && row.getClientRects().length);
  let drag;
  let swallowClick = false;
  let frame;

  function mark(row, after) {
    drag?.target?.classList.remove('reorder-before', 'reorder-after');
    drag.target = row;
    drag.after = after;
    if (row !== drag.row) row?.classList.add(after ? 'reorder-after' : 'reorder-before');
  }

  function locate() {
    const { x, y } = drag;
    const bounds = viewport.getBoundingClientRect();
    const box = list.getBoundingClientRect();
    const inside = x >= Math.max(bounds.left, box.left) - 5 && x <= Math.min(bounds.right, box.right) + 5
      && y >= bounds.top - 5 && y <= bounds.bottom + 5;
    if (!inside) return mark(null, false);
    let distance = Infinity;
    let target;
    let after;
    for (const row of rows()) {
      const rect = row.getBoundingClientRect();
      if (rect.right < bounds.left || rect.left > bounds.right || rect.bottom < bounds.top || rect.top > bounds.bottom) continue;
      const dx = Math.max(rect.left - x, x - rect.right, 0);
      const dy = Math.max(rect.top - y, y - rect.bottom, 0);
      const next = horizontal ? dx : grid ? Math.hypot(dx, dy) : dy;
      if (next >= distance) continue;
      distance = next;
      target = row;
      after = horizontal || grid ? x >= (rect.left + rect.right) / 2 : y >= (rect.top + rect.bottom) / 2;
    }
    mark(target, after);
  }

  function scroll() {
    frame = undefined;
    if (!drag?.started || grid) return;
    const bounds = viewport.getBoundingClientRect();
    const coordinate = horizontal ? drag.x : drag.y;
    const start = horizontal ? bounds.left : bounds.top;
    const end = horizontal ? bounds.right : bounds.bottom;
    if (!drag.target || coordinate < start || coordinate > end) return;
    const edge = Math.min(28, (end - start) / 3);
    const amount = coordinate < start + edge ? -5 : coordinate > end - edge ? 5 : 0;
    if (!amount) return;
    const property = horizontal ? 'scrollLeft' : 'scrollTop';
    const before = viewport[property];
    viewport[property] += amount;
    if (viewport[property] !== before) {
      locate();
      frame = requestAnimationFrame(scroll);
    }
  }

  function finish(commit = false) {
    if (!drag) return;
    const { row, target, after, id, started } = drag;
    drag = undefined;
    if (frame !== undefined) cancelAnimationFrame(frame);
    frame = undefined;
    row.classList.remove('reorder-moving');
    target?.classList.remove('reorder-before', 'reorder-after');
    if (list.hasPointerCapture(id)) list.releasePointerCapture(id);
    if (commit && started && target && target !== row && row.isConnected) move(row, target, after);
  }

  list.addEventListener('pointerdown', event => {
    swallowClick = false;
    if (drag || event.button !== 0 || !event.isPrimary || !handle(event.target)) return;
    const row = event.target.closest('[data-reorder-id]');
    if (!row || row.parentElement !== list) return;
    drag = { row, id: event.pointerId, downX: event.clientX, downY: event.clientY };
  });
  window.addEventListener('pointermove', event => {
    if (drag?.id !== event.pointerId) return;
    if (!drag.row.isConnected || !(event.buttons & 1)) return finish();
    if (!drag.started) {
      if (Math.hypot(event.clientX - drag.downX, event.clientY - drag.downY) < 6) return;
      list.setPointerCapture(event.pointerId);
      drag.row.classList.add('reorder-moving');
      drag.started = swallowClick = true;
    }
    event.preventDefault();
    drag.x = event.clientX;
    drag.y = event.clientY;
    locate();
    if (frame === undefined) frame = requestAnimationFrame(scroll);
  });
  window.addEventListener('pointerup', event => {
    if (drag?.id !== event.pointerId) return;
    if (drag.started) {
      drag.x = event.clientX;
      drag.y = event.clientY;
      locate();
    }
    finish(true);
  });
  for (const type of ['pointercancel', 'lostpointercapture']) {
    window.addEventListener(type, event => { if (drag?.id === event.pointerId) finish(); });
  }
  window.addEventListener('blur', () => finish());
  list.addEventListener('dragstart', event => event.preventDefault());
  list.addEventListener('click', event => {
    if (!swallowClick || event.detail === 0) return;
    swallowClick = false;
    event.preventDefault();
    event.stopImmediatePropagation();
  }, true);
  list.addEventListener('keydown', event => {
    if (event.key === 'Escape' && drag) {
      finish();
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (!event.altKey || !handle(event.target)) return;
    const previous = horizontal || grid ? 'ArrowLeft' : 'ArrowUp';
    const next = horizontal || grid ? 'ArrowRight' : 'ArrowDown';
    if (event.key !== previous && event.key !== next) return;
    event.preventDefault();
    event.stopPropagation();
    const items = rows();
    const row = event.target.closest('[data-reorder-id]');
    const target = items[items.indexOf(row) + (event.key === next ? 1 : -1)];
    if (target && row) move(row, target, event.key === next, true);
  });
}
