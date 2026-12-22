// The session view: the timeline, the follow-up box, and the pane beside them.

import { api } from '../api.js';
import { h, icon, spinner } from '../dom.js';
import { duration, k } from '../format.js';
import * as store from '../store.js';
import { attachments } from './attach.js';
import { barButton, chatBar, fitBox, markIdle, onSendKey, sessionState } from './common.js';
import { AUTONOMIES, effortOptions, modelPicker, plainMode, settingPicker } from './controls.js';
import { dictation } from './dictate.js';
import { mountPanel } from './panel.js';
import { openOutput } from './output.js';
import { skillCommands } from './skills.js';
import { createTimeline } from './timeline.js';

// Scroll and disclosure state, and each session's composer (including any pending send).
// An IPC request can settle after the view was left and opened again.
const places = new Map();
const unfolded = new Map();
const drafts = new Map();

export function forgetSessionView(id) {
  places.delete(id);
  unfolded.delete(id);
  drafts.delete(id);
}

export function mountSession(main, side, app, meta) {
  const entry = store.open(meta);
  if (!drafts.has(entry.id)) drafts.set(entry.id, { text: '', files: [], skills: [], revision: 0, sending: false, awaitingRun: null, error: null, redraw: null });
  const draft = drafts.get(entry.id);
  let gone = false;
  const panel = mountPanel(document.getElementById('inspector-tabs'), side, { id: entry.id, title: meta.title });
  const noticeText = h('p');
  const tryAgain = h('button.btn', { type: 'button', hidden: true, onclick: () => store.reload(entry) }, 'Try again');
  const notice = h('div.view-message', { hidden: true }, noticeText, tryAgain);
  const timelineEl = h('div.timeline');
  const scroller = h('div.timeline-scroll', notice, timelineEl);
  const jump = h('button.jump', { type: 'button', hidden: true, onclick: () => follow(true) });
  const foot = h('footer.session-foot');
  main.append(scroller, jump, foot);

  if (!unfolded.has(entry.id)) unfolded.set(entry.id, new Map());
  const writable = () => entry.live || entry.resumable;
  const timeline = createTimeline(timelineEl, {
    expanded: unfolded.get(entry.id),
    onFoldOpened: pauseForFold,
    canAnswer: () => entry.live && entry.model.running && !entry.error,
    answer: (approval, allow) => api.approve(entry.id, approval, allow),
    // A question is answered when no run is in progress; the answer goes as the next message.
    canReply: () => writable() && !entry.model.running && !entry.error,
    reply: (text) => send(text),
    openOutput: (handle) => openOutput(entry.id, handle),
  });

  // Follow the newest content while the user is at the end; leave the scroll alone once they are not.
  const place = places.get(entry.id) ?? { pinned: entry.live || entry.resumable, top: 0 };
  let pinned = place.pinned;
  let reading = null;
  const endMargin = 32;
  const atEnd = (margin = endMargin) => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < margin;
  const showJump = () => { jump.hidden = pinned || atEnd(reading ? 1 : endMargin); };
  function pauseForFold(fold) {
    // Opening details is a request to read them in place, even if they only overflow
    // after their opening animation or another token. Scrolling to the end resumes following.
    if (pinned || reading) {
      reading = { fold, top: scroller.scrollTop };
      pinned = false;
    }
  }
  function follow(force) {
    if (force) {
      reading = null;
      pinned = true;
    }
    // Hide the bar first: it takes room from the scroller, which moves where the end is.
    showJump();
    if (pinned) scroller.scrollTop = scroller.scrollHeight;
    const waiting = sessionState(entry.meta, entry).approvals > 0;
    const label = waiting ? 'Approval needed' : 'Jump to the end';
    if (jump.textContent !== label) jump.replaceChildren(icon('down', 12), label);
  }
  scroller.addEventListener(
    'scroll',
    () => {
      // A pending scroll event from before the fold opened is not a new scroll.
      if (reading?.top === scroller.scrollTop) return;
      reading = null;
      pinned = atEnd();
      showJump();
    },
    { passive: true },
  );

  // The skills on offer in this workspace, for their titles and for the follow-up box.
  let skillList = [];
  const activeSkills = (model) => (Array.isArray(model.meta.skills) ? model.meta.skills : []);
  const skillTitle = (name) => skillList.find((skill) => skill.name === name)?.title ?? name;

  let stopping = false;
  function requestStop() {
    stopping = true;
    render();
    api.stopSession(entry.id).catch((problem) => {
      stopping = false;
      render();
      fail(problem);
    });
  }

  // Follow-up box. Typing ahead is fine; sending waits for the run to end.
  const box = h('textarea', {
    id: 'followup',
    rows: 1,
    'aria-label': 'Follow-up message',
    placeholder: 'Follow-up',
    oninput: () => {
      draft.revision++;
      draft.text = box.value;
      fitBox(box);
      markIdle(sendButton, box);
    },
    onkeydown: (event) => skills.key(event) || onSendKey(event, send),
  });
  box.value = draft.text;

  // A sidebar/inspector toggle, drag or window resize can rewrap the draft without an input event.
  // Observe only actual width changes so setting the height cannot start a measurement loop.
  let boxWidth = 0;
  const sizes = new ResizeObserver((entries) => {
    for (const { target, contentRect } of entries) {
      if (target === box) {
        const { width } = contentRect;
        if (width > 0 && width !== boxWidth) {
          boxWidth = width;
          const top = box.scrollTop;
          fitBox(box);
          box.scrollTop = top;
          follow();
        } else {
          boxWidth = width;
        }
      } else {
        // A fold may have made scrolling possible, without scroll or stream events.
        if (reading && (!reading.fold.isConnected || reading.fold.closest('.fold:not(.is-open)')) && atEnd(1)) {
          reading = null;
          pinned = true;
        }
        showJump();
      }
    }
  });
  sizes.observe(timelineEl);
  sizes.observe(box);
  // Skills go with the next message, as commands typed into the box. What the session has is on
  // for good, and the conventional loop takes none.
  const skills = skillCommands({
    box,
    list: () => skillList,
    usable: () => !plainMode(entry.model?.meta.mode),
    locked: () => (entry.model ? activeSkills(entry.model) : []),
    value: draft.skills,
    onChange: (names) => { if (!gone) draft.skills = names; },
  });
  const sendButton = barButton('send-followup', 'Send', icon('send', 16), send);
  // While a run is in progress the same place stops it.
  const stopButton = barButton('stop-session', 'Stop', icon('stop', 12), requestStop, 'soft');
  stopButton.hidden = true;
  const files = attachments({
    start: () => entry.meta.cwd,
    value: draft.files,
    onChange: (paths) => { if (!gone) draft.files = paths; },
  });
  const sendError = h('div.form-error', { role: 'alert', hidden: true });
  const fail = (problem) => {
    sendError.textContent = String(problem);
    sendError.hidden = false;
  };
  const mic = dictation({ box, fail });
  // Between a message being accepted and its `user` event arriving, the run has not visibly started.
  // Holds how many messages the timeline had when the last one was sent, until it shows one more.
  // Not "until a redraw sees the run": a run can start and end between two redraws.
  const messages = () => entry.model.items.filter((item) => item.kind === 'user').length;

  /**
   * Sends what is in the box, or `answer` (a question's, which leaves the box alone and throws a
   * failure back to the question's card, where it is shown).
   */
  async function send(answer) {
    const own = typeof answer === 'string';
    // A command typed out and sent is taken now. Alone in the box, it was all there was to do.
    if (!own && skills.take()) return;
    const text = own ? answer : box.value.trim();
    if (!text) return;
    if (!writable() || sendButton.disabled || sendButton.hidden) {
      // A question card awaits this action and only enables its buttons again on a failure.
      if (own) throw new Error('Wait for the current message to finish, then try again.');
      return;
    }
    const before = messages();
    const revision = draft.revision;
    const selected = own ? { skills: [], files: [] } : { skills: draft.skills, files: draft.files };
    draft.sending = true;
    draft.error = null;
    sendError.hidden = true;
    mic.stop();
    render();
    try {
      await api.sendMessage(entry.id, text, selected.skills, own ? {} : changes(), selected.files);
      // A session from an earlier launch has been brought back by the message: follow it from here.
      store.resume(entry);
      if (!own && draft.revision === revision) draft.text = '';
      // The current composer can be a new instance by now. Settle the draft as
      // well as the visible chips, without removing files/skills picked since Send.
      draft.awaitingRun = before;
      if (own) return; // A question card owns neither the composer chips nor its pending settings.
      const keptSkills = draft.skills.filter((name) => !selected.skills.includes(name));
      const keptFiles = draft.files.filter((path) => !selected.files.includes(path));
      draft.redraw?.(selected);
      draft.skills = keptSkills;
      draft.files = keptFiles;
    } catch (problem) {
      if (own) throw problem;
      draft.error = String(problem);
    } finally {
      draft.sending = false;
      draft.redraw?.();
    }
  }

  // In the bar and under it, what the next message goes with. The effort, the model and the
  // autonomy show what the session has until another is picked: that goes with the next message,
  // and is the session's from then on.
  const effortSlot = h('span.contents');
  const modelSlot = h('span.contents');
  const autonomySlot = h('span.contents');
  const hint = h('span.chat-hint', 'Type / for skills');
  const swapNote = h('div.chat-note', { role: 'status', hidden: true });
  // The session's goal, while it has one: what the end of each run is held to. `/goal` sets and clears it.
  const goalText = h('span.goal-text');
  const goalNote = h('div.chat-note.goal-note', { role: 'status', hidden: true }, icon('flag', 12), goalText);
  function drawGoal(model) {
    const goal = model.meta.goal;
    goalNote.hidden = !goal?.text;
    if (!goal?.text) return;
    const text = `${goal.met ? 'Goal met' : 'Goal'}: ${goal.text}`;
    goalText.textContent = text;
    goalNote.dataset.tooltip = text;
  }
  const wanted = { provider: null, model: null, effort: null, autonomy: null };
  // The policy as the pickers name it: the engine's `ratchet-low` is Auto.
  const policy = (effort) => (effort === 'ratchet-low' ? 'ratchet' : effort);

  /** What the next message would change: only what differs from what the session has. */
  function changes() {
    const { provider, model, effort, autonomy } = entry.model.meta;
    const next = {};
    if (wanted.provider !== null && (wanted.provider !== provider || wanted.model !== model)) Object.assign(next, { provider: wanted.provider, model: wanted.model });
    if (wanted.effort !== null && wanted.effort !== policy(effort)) next.effort = wanted.effort;
    if (wanted.autonomy !== null && wanted.autonomy !== (autonomy ?? 'auto')) next.autonomy = wanted.autonomy;
    return next;
  }

  /** What a change will cost that a message otherwise does not: said over the box, before it is sent. */
  function drawNote() {
    const next = changes();
    // No stats until the first answer has come.
    const size = entry.model.stats?.context_tokens ?? 0;
    const whole = `the whole conversation${size > 0 ? `: ${k(size)} tokens` : ''}`;
    const text = next.provider ? `${next.model ?? 'The new model'} will read ${whole}, none of it cached` : next.effort ? `On some providers a new effort rereads ${whole}` : '';
    swapNote.textContent = text;
    swapNote.hidden = !text;
  }

  let pickersShown = null;
  function renderPickers(model) {
    const { meta } = model;
    const signature = () => [meta.provider, meta.model, meta.effort, meta.autonomy, meta.simulated, '|', ...Object.values(wanted)].join(' ');
    drawNote();
    if (signature() === pickersShown) return;
    pickersShown = signature();
    // A choice made here is shown by its own picker: no redraw, which would take the focus from it.
    const choose = (change) => {
      Object.assign(wanted, change);
      pickersShown = signature();
      drawNote();
    };
    const effort = wanted.effort ?? policy(meta.effort);
    effortSlot.replaceChildren(settingPicker('effort', 'Effort', effortOptions(effort), effort, (value) => choose({ effort: value })));
    // A stand-in has no model to change.
    modelSlot.replaceChildren(...(meta.simulated ? [] : [modelPicker(app.state, wanted.provider !== null ? wanted : meta, choose, 'end')]));
    autonomySlot.replaceChildren(settingPicker('autonomy', 'Permissions', AUTONOMIES, wanted.autonomy ?? meta.autonomy ?? 'auto', (value) => choose({ autonomy: value })));
  }

  let stopShown = '';
  function renderFoot(model) {
    // A session from an earlier launch that cannot be continued is read-only, as the inspector says.
    foot.hidden = !writable();
    if (foot.hidden) return;
    drawGoal(model);
    if (!foot.firstChild) {
      foot.append(chatBar({ over: [goalNote, swapNote, sendError], files, skills, box, start: effortSlot, end: [modelSlot, mic.button, stopButton, sendButton], under: [autonomySlot, hint] }));
      // As tall as a draft brought back from an earlier visit.
      fitBox(box);
    }
    if (!model.running) stopping = false;
    sendButton.hidden = model.running;
    sendButton.disabled = draft.sending || draft.awaitingRun !== null || Boolean(entry.error);
    stopButton.hidden = !model.running;
    stopButton.disabled = stopping;
    if (stopShown !== String(stopping)) {
      stopShown = String(stopping);
      stopButton.replaceChildren(stopping ? spinner() : icon('stop', 12));
    }
    markIdle(sendButton, box);
    hint.hidden = plainMode(model.meta.mode);
    skills.refresh();
    // Not while a menu may be open: a redraw would close it.
    if (!foot.querySelector('.pick[aria-expanded="true"]')) renderPickers(model);
  }

  let ticker = null;
  const tick = () => {
    const now = Date.now();
    for (const el of main.querySelectorAll('[data-since]')) {
      const text = duration(Math.max(0, now - Number(el.dataset.since)));
      if (el.textContent !== text) el.textContent = text;
    }
  };

  let placed = false;
  let wasRunning = null;
  function render() {
    // A send or a stop that settles after the view was left has nothing to draw into.
    if (gone) return;
    const model = entry.model;
    // Initial loading belongs in the conversation. Once loaded, a reconnect error
    // belongs beside the composer, where it stays visible regardless of scroll position.
    if (model && notice.parentNode === scroller) {
      main.insertBefore(notice, foot);
      notice.classList.add('session-sync');
    }
    notice.hidden = Boolean(model) && !entry.error;
    if (!notice.hidden) {
      const text = entry.error ? `${model ? 'Could not catch up with this session. ' : ''}${entry.error}` : 'Loading…';
      if (noticeText.textContent !== text) {
        noticeText.setAttribute('role', entry.error ? 'alert' : 'status');
        noticeText.textContent = text;
      }
      tryAgain.hidden = !entry.error;
      tryAgain.disabled = entry.syncing;
    }
    if (!model) return;
    if (draft.awaitingRun !== null && messages() > draft.awaitingRun) draft.awaitingRun = null;
    if (box.value !== draft.text) {
      box.value = draft.text;
      fitBox(box);
    }
    timeline.update(model.items);
    renderFoot(model);
    // A run that has just ended may have changed the files and left something to push.
    if (wasRunning !== model.running) {
      wasRunning = model.running;
      if (wasRunning === false && placed) panel.runEnded();
    }
    panel.update(model, { state: sessionState(entry.meta, entry), home: app.state.home, skills: activeSkills(model).map(skillTitle) });
    if (!placed && !pinned) scroller.scrollTop = place.top;
    placed = true;
    follow();
    // Only live turn headers and their expanded tool rows display elapsed time.
    if (model.openTurn !== null) {
      ticker ??= setInterval(tick, 200);
      tick();
    } else if (ticker !== null) {
      clearInterval(ticker);
      ticker = null;
    }
  }

  let frame = 0;
  let streamTurn = null;
  let fullRender = false;
  const unlisten = store.onChange((changed, event) => {
    if (changed !== entry) return;
    fullRender ||= event?.type !== 'delta' || (streamTurn !== null && streamTurn !== event.turn);
    if (event?.type === 'delta') streamTurn = event.turn;
    frame ||= requestAnimationFrame(() => {
      frame = 0;
      const turn = entry.model?.turns.get(streamTurn);
      const patched = !fullRender && timeline.stream(turn);
      fullRender = false;
      streamTurn = null;
      if (patched) follow();
      else render();
    });
  });
  function redrawDraft(sent) {
    if (sent) {
      skills.remove(sent.skills);
      files.remove(sent.files);
      reading = null;
      pinned = true;
      return; // Draw once sending is cleared in the completion path.
    }
    if (draft.error !== null) fail(draft.error);
    render();
  }
  draft.redraw = redrawDraft;
  redrawDraft();
  api.skills(entry.meta.cwd).then(
    (listed) => {
      if (gone) return;
      skillList = listed;
      render();
    },
    // Without the list, skills go by their names.
    () => {},
  );

  return {
    unmount() {
      gone = true;
      unlisten();
      sizes.disconnect();
      clearInterval(ticker);
      cancelAnimationFrame(frame);
      places.set(entry.id, { pinned, top: scroller.scrollTop });
      if (draft.redraw === redrawDraft) draft.redraw = null;
      mic.stop();
      panel.unmount();
    },
  };
}
