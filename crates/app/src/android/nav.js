// D-pad navigation and Back for the Android app (crates/app/src/android). Installed once by an eval
// in mod.rs, which reads the messages sent from here with `dioxus.send`:
//   "back"        Android Back (or the TV remote's Back): MediaBridge raises `tgd-back` on window.
//   "toggle"      a media play/pause key the WebView received instead of the media session.
// Arrow keys move the focus to the nearest focusable element (links, buttons, fields) in that direction, as a
// TV launcher does; Enter (the remote's centre key) clicks the focused link or button, which they do by themselves.
(function () {
  if (window.__tgdNav) return;
  window.__tgdNav = true;

  const FOCUSABLE = 'a[href], button, input, select, textarea, summary, [tabindex]:not([tabindex="-1"])';
  const focusable = (el) => el && el.matches && el.matches(FOCUSABLE);

  // The closed sidebar keeps its size but is hidden: focusing something in it does nothing, and the D-pad is stuck.
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    // A link in a closed folder has a size and counts as visible to CSS; only checkVisibility knows.
    return r.width > 0 && r.height > 0 && !el.disabled && el.checkVisibility({ checkVisibilityCSS: true });
  };

  const centre = (r) => ({ x: r.left + r.width / 2, y: r.top + r.height / 2 });

  // Sideways distance: none to a wide button that spans the place, wherever its centre is.
  const off = (at, from, to) => (at >= from && at <= to ? 0 : Math.abs((from + to) / 2 - at));

  function nearest(from, dir) {
    const a = from.getBoundingClientRect();
    const ca = centre(a);
    let best = null;
    let bestScore = Infinity;
    for (const el of document.querySelectorAll(FOCUSABLE)) {
      if (el === from || !visible(el)) continue;
      const b = el.getBoundingClientRect();
      const cb = centre(b);
      const dx = cb.x - ca.x;
      const dy = cb.y - ca.y;
      let along, across;
      if (dir === 'ArrowDown') { if (b.top < a.bottom - 2) continue; along = dy; across = off(ca.x, b.left, b.right); }
      else if (dir === 'ArrowUp') { if (b.bottom > a.top + 2) continue; along = -dy; across = off(ca.x, b.left, b.right); }
      else if (dir === 'ArrowRight') { if (b.left < a.right - 2) continue; along = dx; across = off(ca.y, b.top, b.bottom); }
      else { if (b.right > a.left + 2) continue; along = -dx; across = off(ca.y, b.top, b.bottom); }
      // Sideways means sideways: nothing to the left of a centred button is not the logo far above it.
      const level = b.top < a.bottom && b.bottom > a.top;
      if ((dir === 'ArrowLeft' || dir === 'ArrowRight') && !level && across > along) continue;
      // Prefer what is straight ahead: sideways distance weighs more than distance along.
      const score = along + across * 3;
      if (score < bestScore) { bestScore = score; best = el; }
    }
    return best;
  }

  let intentAt = 0;
  let remembered = null; // where the user left the focus, on a TV
  const firstVisible = (selector) => [...document.querySelectorAll(selector)].find(visible);

  const within = (scope) => scope + ' ' + FOCUSABLE.split(', ').join(', ' + scope + ' ');
  const focusQuietly = (el) => {
    window.__tgdFocusing = true;
    el.focus({ preventScroll: true });
    window.__tgdFocusing = false;
    el.scrollIntoView({ block: 'nearest' });
  };
  let waitTimer = null;

  // Focuses the list's playing row, else its first row, else the top of the page. Only on a TV: on a touch
  // screen a focused row would just look selected. Without `force`, keeps a focus that is already on a
  // visible item. A page's rows render after it opens, so for two seconds the rows still take the focus
  // from the top of the page, unless the user has pressed a key since.
  window.tgdFocusFirst = function (force) {
    if (!document.querySelector('.tv')) return;
    const active = document.activeElement;
    if (!force && focusable(active) && visible(active)) return;
    const row = () => firstVisible('main .currently-playing button, main .currently-playing a')
      || firstVisible(within('main article.content tbody'));
    const el = row() || firstVisible(within('main')) || firstVisible(FOCUSABLE);
    if (el) focusQuietly(el);
    clearInterval(waitTimer);
    if (row()) return;
    const asked = Date.now();
    waitTimer = setInterval(() => {
      if (intentAt > asked || Date.now() - asked > 2000) { clearInterval(waitTimer); return; }
      const r = row();
      if (r) { clearInterval(waitTimer); focusQuietly(r); }
    }, 100);
  };

  document.addEventListener('keydown', (e) => {
    if (e.key === 'MediaPlayPause') { dioxus.send('toggle'); e.preventDefault(); return; }
    if (!e.key.startsWith('Arrow')) return;
    let active = document.activeElement;
    // A button that was disabled while it worked (Refresh) lost the focus: go on from it, not from the top.
    if ((!active || active === document.body) && remembered && remembered.isConnected && visible(remembered)) active = remembered;
    if (active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA') && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) return;
    if (!focusable(active) || !visible(active)) {
      // A focused container (the opened sidebar takes the focus itself) hands it to its first item.
      // The sidebar's is the open playlist, else the first below its header.
      const items = active && active !== document.body && active.querySelectorAll
        ? [...active.querySelectorAll(FOCUSABLE)].filter(visible) : [];
      const inside = items.find((el) => el.matches('.active')) || items.find((el) => !el.closest('.sidebar-head')) || items[0];
      const el = inside || firstVisible('main ' + FOCUSABLE.split(', ').join(', main ')) || firstVisible(FOCUSABLE);
      if (el) el.focus({ preventScroll: true });
      e.preventDefault();
      return;
    }
    const next = nearest(active, e.key);
    if (next) {
      next.focus({ preventScroll: true });
      next.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
    e.preventDefault();
  });

  // Focus that moves with no key press or tap (on the Bravia, the WebView takes focus back after the media
  // session starts and lands on the player's first button) goes back to where the user left it.
  const intent = () => { intentAt = Date.now(); };
  document.addEventListener('keydown', intent, true);
  document.addEventListener('pointerdown', intent, true);
  document.addEventListener('focusin', (e) => {
    if (!document.querySelector('.tv')) return;
    const el = e.target;
    // The app's own moves to a container (the opened sidebar) are meant; the stray ones land on a button.
    if (!focusable(el)) return;
    const meant = Date.now() - intentAt < 600 || window.__tgdFocusing;
    if (meant) {
      if (focusable(el)) remembered = el;
      return;
    }
    if (el === remembered) return;
    if (remembered && remembered.isConnected && visible(remembered)) remembered.focus({ preventScroll: true });
    else window.tgdFocusFirst(true);
  });

  window.addEventListener('tgd-back', () => dioxus.send('back'));
})();
