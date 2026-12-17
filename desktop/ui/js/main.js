// App shell: loads the engine state, owns navigation between the three views, keeps the sidebar current.

import { api } from './api.js';
import { startBackdrop } from './backdrop.js';
import { mountWindowControls } from './chrome.js';
import { h, icon } from './dom.js';
import { applyHooks } from './hooks.js';
import { mountMenuBar } from './menubar.js';
import { mountPaneToggles } from './panes.js';
import * as store from './store.js';
import { settleUnsaved } from './unsaved.js';
import { mountNewSession } from './views/new-session.js';
import { mountPanel } from './views/panel.js';
import { forgetSessionView, mountSession } from './views/session.js';
import { mountSettings } from './views/settings.js';
import { listSignature, renderSessionList } from './views/sidebar.js';

const main = document.getElementById('main');
const side = document.getElementById('inspector-body');
const list = document.getElementById('session-list');
const newLink = document.getElementById('new-session');
const settingsLink = document.getElementById('open-settings');
const backLink = document.getElementById('nav-back');
const forwardLink = document.getElementById('nav-forward');

// The title bar and the glass belong to the window, not to the engine: neither waits for it.
mountWindowControls();
mountPaneToggles();
startBackdrop();
newLink.prepend(icon('plus'));
settingsLink.prepend(icon('sliders'));
backLink.append(icon('back'));
forwardLink.append(icon('chevron'));

let mounted = null;
let emptyPanel = null;
let listShown = null;

// The views gone through, oldest first, and which of them is shown: what the two arrows of the
// title bar walk.
const trail = [];
let at = -1;
const sameView = (a, b) => a.name === b.name && a.id === b.id;

function syncArrows() {
  backLink.disabled = at <= 0;
  forwardLink.disabled = at >= trail.length - 1;
}

/** Takes a session that is gone out of the trail, so that neither arrow leads to it. */
function untrail(id) {
  for (let i = trail.length - 1; i >= 0; i--) {
    if (trail[i].name !== 'session' || trail[i].id !== id) continue;
    trail.splice(i, 1);
    if (i <= at) at--;
    // The two views it stood between may be one and the same: a step from one to the other would go nowhere.
    if (i > 0 && i < trail.length && sameView(trail[i - 1], trail[i])) {
      trail.splice(i, 1);
      if (i <= at) at--;
    }
  }
}

const markCurrent = (link, current) => (current ? link.setAttribute('aria-current', 'page') : link.removeAttribute('aria-current'));

const app = {
  /** The engine's `AppState`: providers, defaults, paths. */
  state: null,
  /** Session listing, newest first. */
  sessions: [],
  view: { name: 'new' },

  /**
   * Switches the main column to `{ name: 'new' | 'settings' }` or `{ name: 'session', id }`. A view
   * gone to joins the trail, ahead of which nothing is left; `visit` is false for a step along it.
   */
  show(view, visit = true) {
    mounted?.unmount?.();
    emptyPanel?.unmount();
    emptyPanel = null;
    app.view = view;
    if (visit && !(at >= 0 && sameView(trail[at], view))) {
      trail.splice(at + 1);
      at = trail.push(view) - 1;
    }
    syncArrows();
    // For the stylesheets: a new session opens on the bare glass (styles/glass.css).
    document.documentElement.dataset.view = view.name;
    main.replaceChildren();
    side.replaceChildren();
    const meta = view.name === 'session' && app.sessions.find((session) => session.id === view.id);
    if (meta) {
      mounted = mountSession(main, side, app, meta);
    } else if (view.name === 'session') {
      main.append(h('div.view-message', h('p', `There is no session ${view.id}.`)));
      mounted = null;
    } else {
      mounted = view.name === 'settings' ? mountSettings(main, app, view.section) : mountNewSession(main, app);
    }
    // The inspector's tabs belong to the window even when there is no session to inspect.
    if (!meta) emptyPanel = mountPanel(document.getElementById('inspector-tabs'), side);
    markCurrent(newLink, view.name === 'new');
    markCurrent(settingsLink, view.name === 'settings');
    drawSessionList();
  },

  async reloadState() {
    app.state = await api.appState();
  },

  /** Adds a session that was just started; do not navigate if the user has left its form. */
  opened(meta, { focus = true } = {}) {
    // The native start reply is authoritative. Subscribe now without a redundant listing.
    store.open(meta);
    app.sessions = [meta, ...app.sessions.filter(({ id }) => id !== meta.id)];
    if (focus) app.show({ name: 'session', id: meta.id });
    else drawSessionList();
  },

  /** The scripted walkthrough, for the SAGE_UI_AUTODEMO test hook only: users are not offered it. */
  async playDemo() {
    await app.opened(await api.startDemo());
  },
};

/** Goes where the user asked to, once what they typed in Settings is saved or let go. */
async function go(view) {
  if (await settleUnsaved()) app.show(view);
}

/** One view back along the trail (`by` -1) or forward again (1). */
async function step(by) {
  if (!trail[at + by] || !(await settleUnsaved())) return;
  // Another navigation request can have completed while both waited for a save.
  const to = trail[at + by];
  if (!to) return;
  at += by;
  app.show(to, false);
}

// What the session list asks of the shell: to show a session, and to follow one that was renamed
// or deleted from its menu.
const sessionActs = {
  open: (id) => go({ name: 'session', id }),
  renamed(meta) {
    // The native reply is authoritative. A failed refresh must not hide a successful change.
    app.sessions = app.sessions.map((session) => session.id === meta.id ? meta : session);
    store.retitle(meta.id, meta.title);
    drawSessionList();
  },
  beforeDelete(id) {
    return app.view.name !== 'session' || app.view.id !== id || settleUnsaved();
  },
  deleted(id) {
    store.forget(id);
    untrail(id);
    app.sessions = app.sessions.filter((session) => session.id !== id);
    // The one that was open is gone: back to where a session starts.
    if (app.view.name === 'session' && app.view.id === id) app.show({ name: 'new' });
    forgetSessionView(id);
    syncArrows();
    drawSessionList();
  },
};

function drawSessionList() {
  const currentId = app.view.name === 'session' ? app.view.id : null;
  const signature = listSignature(app.sessions, currentId);
  if (signature === listShown) return;
  listShown = signature;
  renderSessionList(list, app.sessions, currentId, app.state.home, sessionActs);
}

async function initialize() {
  main.replaceChildren(h('div.view-message', h('p', 'Loading Sage…')));
  try {
    [app.state, app.sessions] = await Promise.all([api.appState(), api.listSessions()]);
  } catch (problem) {
    const retry = h('button.btn', { type: 'button', onclick: initialize }, 'Try again');
    main.replaceChildren(h('div.view-message', h('p', { role: 'alert' }, `Sage could not start. ${problem}`), retry));
    retry.focus();
    return;
  }
  newLink.addEventListener('click', () => go({ name: 'new' }));
  settingsLink.addEventListener('click', () => go({ name: 'settings' }));
  backLink.addEventListener('click', () => step(-1));
  forwardLink.addEventListener('click', () => step(1));
  mountMenuBar(document.getElementById('menubar'), { app, go, back: () => step(-1), forward: () => step(1), canGoBack: () => at > 0, canGoForward: () => at < trail.length - 1 });
  let listFrame = 0;
  store.onChange((_entry, event) => {
    // Text deltas do not change a session's sidebar title, phase, outcome or approvals.
    if (event?.type !== 'delta') listFrame ||= requestAnimationFrame(() => ((listFrame = 0), drawSessionList()));
  });
  try {
    await applyHooks(app);
  } catch (problem) {
    if (!mounted) app.show({ name: 'new' });
    throw problem;
  }
}

await initialize();
