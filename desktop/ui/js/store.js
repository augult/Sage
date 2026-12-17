// Sessions the UI has opened. Each keeps its view-model for the life of the window; a session the
// engine still runs also keeps exactly one subscription, so nothing is missed while it is off screen.
// A session from an earlier launch is read from its log. One that can be continued (`resumable`) is
// subscribed to once a message has brought it back: `resume`.

import { api } from './api.js';
import { apply, replay, seal } from './model.js';

const entries = new Map();
const listeners = new Set();
// Only the latest buffered text is useful during a long IPC outage. Durable events that
// fall out can be read again; a final model event replaces any missing transient text.
const BUFFER_LIMIT = 1024;

function buffer(entry, event) {
  if (entry.queue.length >= BUFFER_LIMIT) entry.queue.splice(0, BUFFER_LIMIT / 2);
  entry.queue.push(event);
}

/** `listener(entry)` runs after every change to any opened session. Returns the unsubscribe function. */
export function onChange(listener) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export const get = (id) => entries.get(id);

/** A session that was renamed is shown under its new title wherever it is open. */
export function retitle(id, title) {
  const entry = entries.get(id);
  if (!entry) return;
  entry.meta = { ...entry.meta, title };
  if (entry.model) {
    entry.model.meta = { ...entry.model.meta, title };
    // The pane beside the conversation names the session: it is drawn again.
    entry.model.sideRev++;
  }
  notify(entry);
}

/** A session that was deleted is let go of: what is still on its way from it has nowhere to arrive. */
export function forget(id) {
  entries.delete(id);
}

/** Returns the entry for a session, loading it on first use. `entry.model` is null until loaded. */
export function open(meta) {
  let entry = entries.get(meta.id);
  if (!entry) {
    const stored = meta.status === 'closed' || meta.status === 'resumable';
    entry = { id: meta.id, meta, live: !stored, resumable: meta.status === 'resumable', model: null, error: null, subscribed: false, syncing: false, queue: [] };
    entries.set(meta.id, entry);
    sync(entry);
  }
  return entry;
}

/**
 * (Re)builds the view-model from the stored events. The first call for a live session also
 * subscribes; later calls repair a feed that lagged. Live events wait in the queue meanwhile and
 * are applied afterwards, where `apply` drops the ones the stored log already covered.
 */
async function sync(entry, incremental = false) {
  if (entry.syncing) return;
  entry.syncing = true;
  if (entry.error) notify(entry);
  const catchUp = incremental && entry.model && entry.subscribed;
  try {
    if (catchUp) {
      const through = entry.queue.at(-1)?.seq ?? entry.model.lastSeq;
      const stored = await api.sessionEvents(entry.id, entry.model.lastSeq);
      // The snapshot includes every retained event through the event that initiated the
      // request, or later. Do not mask a *new* dropout after the snapshot was taken.
      const covered = Math.max(through, stored.at(-1)?.seq ?? 0);
      const queued = entry.queue.splice(0);
      const events = stored.concat(queued.filter((event) => event.seq <= covered));
      events.sort((left, right) => left.seq - right.seq);
      for (const event of events) apply(entry.model, event);
      entry.queue = queued.filter((event) => event.seq > covered);
    } else {
      const stored = entry.live && !entry.subscribed ? await api.subscribe(entry.id, (event) => receive(entry, event)) : await api.sessionEvents(entry.id);
      entry.subscribed = entry.live;
      entry.model = replay(entry.meta, stored);
    }
    if (!entry.live) seal(entry.model);
    entry.error = null;
  } catch (error) {
    // Leave the cursor and buffer in place. Applying a later event before retrying would
    // make every missing earlier event look like a duplicate forever.
    entry.error = String(error);
  } finally {
    entry.syncing = false;
  }
  if (!entry.error) {
    for (const event of entry.queue.splice(0)) receive(entry, event);
  }
  notify(entry);
}

export const reload = (entry) => sync(entry, Boolean(entry.model && entry.live && entry.subscribed));

/**
 * A stored session that was sent a message is the engine's to run from now on: subscribe, and
 * rebuild the view from its log, which has grown by the resumption and the message. The rebuild
 * is from the whole log, so nothing shows twice.
 */
export function resume(entry) {
  if (entry.live) return;
  entry.live = true;
  entry.resumable = false;
  entry.meta = { ...entry.meta, status: 'idle', why_closed: null };
  entry.subscribed = false;
  sync(entry);
}

function receive(entry, event) {
  if (!event || !Number.isSafeInteger(event.seq)) return;
  if (entry.syncing || entry.error) {
    buffer(entry, event);
    return;
  }
  const model = entry.model;
  if (!model || event.seq <= model.lastSeq) return;
  // Use the replay cursor, not the last live packet: the very first live event could
  // already follow a gap. A transient gap costs one read; durable history is restored.
  if (event.seq > model.lastSeq + 1) {
    buffer(entry, event);
    sync(entry, true);
  } else if (apply(model, event)) {
    notify(entry, event);
  }
}

function notify(entry, event) {
  for (const listener of listeners) listener(entry, event);
}
