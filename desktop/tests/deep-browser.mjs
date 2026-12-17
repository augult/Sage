// App lifecycle regressions through the actual frontend and controllable synthetic IPC.
import assert from 'node:assert/strict';

const viewport = { width: 1320, height: 860 };
const wait = { timeout: 5000 };

async function openCode(page) {
  const toggle = page.locator('#toggle-inspector');
  if ((await page.locator('html').getAttribute('data-inspector')) !== 'on') await toggle.click(wait);
  await page.getByRole('tab', { name: 'Code' }).click(wait);
}

export async function checkFollowupSwitch(browser, port) {
  for (const outcome of ['accepted', 'accepted-over-new-draft', 'failed']) {
    const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
    try {
      await page.goto(`http://127.0.0.1:${port}/?view=session&rich&live`);
      const draft = page.getByRole('textbox', { name: 'Follow-up message' });
      const settings = page.locator('#open-settings');
      const session = page.locator('#session-list [data-session="fixture-hello"]');
      const send = page.getByRole('button', { name: 'Send', exact: true });
      await draft.fill('A follow-up to send once', wait);
      await page.evaluate(() => {
        const fixture = window.uiFixture;
        fixture.onSend = () => new Promise((resolve, reject) => {
          fixture.finishSend = resolve;
          fixture.failSend = () => reject(new Error('Fixture send failed'));
        });
      });
      await send.click();
      await page.waitForFunction(() => window.uiFixture.finishSend);
      await settings.click();
      await session.click();
      await draft.waitFor(wait);
      const duplicateWasPossible = !(await send.isDisabled());
      if (outcome === 'accepted-over-new-draft') await draft.fill('New text typed while sending');
      // The request settles while a second instance of this chat view is mounted.
      if (outcome === 'failed') {
        await page.evaluate(() => window.uiFixture.failSend());
        await page.getByText('Fixture send failed', { exact: false }).waitFor(wait);
        assert.equal(await draft.inputValue(), 'A follow-up to send once');
        assert.equal(await send.isEnabled(), true);
      } else {
        await page.evaluate(() => {
          const fixture = window.uiFixture;
          fixture.emit({ seq: 9, type: 'user', text: 'A follow-up to send once', ts: Date.now() });
          fixture.emit({ seq: 10, type: 'finish', status: 'yielded' });
          fixture.finishSend();
        });
        await page.getByText('A follow-up to send once', { exact: true }).waitFor(wait);
        assert.equal(await draft.inputValue(), outcome === 'accepted' ? '' : 'New text typed while sending', 'Send acceptance left the wrong text in the remounted composer');
      }
      assert.equal(duplicateWasPossible, false, 'Remount enabled Send while the request was pending');
      assert.equal(await page.evaluate(() => window.uiFixture.calls.filter(call => call.command === 'send_message').length), 1);
    } finally {
      await page.close();
    }
  }
  console.log('Follow-up remount: no duplicate send; only accepted drafts clear, and failures stay visible');
}

export async function checkDeleteSwitch(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich`);
    await openCode(page);
    const file = (name) => page.locator('.tree-row').filter({ hasText: name });
    const editor = page.getByRole('textbox', { name: 'File' });
    const original = 'README-with-a-long-filename.md';
    await file(original).click(wait);
    await editor.waitFor(wait);
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.onDelete = () => new Promise(resolve => { fixture.finishDelete = resolve; });
    });
    await file(original).focus();
    await page.keyboard.press('Delete');
    const dialog = page.locator('dialog.confirm-delete');
    await dialog.getByRole('button', { name: 'Delete', exact: true }).click(wait);
    await page.waitForFunction(() => window.uiFixture.finishDelete);
    // The dialog can currently be dismissed while the backend command is pending.
    // Opening and editing another file must not make it the target of delete completion.
    await dialog.getByRole('button', { name: 'Cancel', exact: true }).click(wait);
    await file('src').click(wait);
    await file('Navigation.js').click(wait);
    await page.locator('.code-path').getByText('src/Navigation.js', { exact: true }).waitFor(wait);
    await editor.fill('Unsaved text for the other file');
    await page.evaluate(() => window.uiFixture.finishDelete());
    await file(original).waitFor({ state: 'detached', ...wait });
    assert.equal(await editor.isVisible(), true, 'Deleting the old file closed the new editor');
    assert.equal(await editor.inputValue(), 'Unsaved text for the other file');
    console.log('Delete completion: editor kept the later file and its draft intact');
  } finally {
    await page.close();
  }
}

// Back/forward must agree with the view that they actually show, even across pending saves.
export async function checkBackDuringSave(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?rich`);
    const view = (name) => page.locator(`html[data-view="${name}"]`).waitFor(wait);
    await view('new');
    await page.locator('#open-settings').click(wait);
    await view('settings');
    await page.locator('#session-list [data-session="fixture-hello"]').click(wait);
    await view('session');
    await openCode(page);
    await page.locator('.tree-row').filter({ hasText: 'README-with-a-long-filename.md' }).click(wait);
    const editor = page.getByRole('textbox', { name: 'File' });
    await editor.fill('Changes being saved', wait);
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.onWrite = () => new Promise(resolve => { fixture.finishWrite = resolve; });
    });
    await page.getByRole('button', { name: 'Save', exact: true }).click(wait);
    await page.waitForFunction(() => window.uiFixture.finishWrite);
    await page.locator('#nav-back').click(wait);
    await page.locator('#nav-back').click(wait);
    await page.evaluate(() => window.uiFixture.finishWrite());
    await view('new');
    await page.locator('#nav-forward').click(wait);
    await view('settings');
    await page.locator('#nav-forward').click(wait);
    await view('session');
    assert.equal(await page.locator('#nav-forward').isDisabled(), true);
    console.log('Navigation: overlapping Back actions crossed correct views after the save');
  } finally {
    await page.close();
  }
}

export async function checkGitLoadOnce(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich`);
    await openCode(page);
    await page.getByRole('tab', { name: 'GitHub' }).click(wait);
    await page.locator('#open-settings').click(wait);
    await page.locator('html[data-view="settings"]').waitFor(wait);
    const count = () => page.evaluate(() => window.uiFixture.calls.filter(call => call.command === 'git_state').length);
    const before = await count();
    await page.locator('#session-list [data-session="fixture-hello"]').click(wait);
    await page.getByRole('tab', { name: 'GitHub', selected: true }).waitFor(wait);
    assert.equal((await count()) - before, 1, 'Mounting an already-selected GitHub pane requested the same Git state twice');
    console.log('Git inspector: one Git state read on mount, including with GitHub selected');
  } finally {
    await page.close();
  }
}

export async function checkRenameAfterListingFailure(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich`);
    const session = page.locator('#session-list [data-session="fixture-hello"]');
    await session.focus(wait);
    await page.keyboard.press('F2');
    const rename = page.locator('dialog.rename-session');
    await rename.getByRole('textbox', { name: 'Title' }).fill('Renamed while list is unavailable', wait);
    await page.evaluate(() => { window.uiFixture.listError = 'Fixture list unavailable after rename'; });
    await rename.getByRole('button', { name: 'Rename', exact: true }).click(wait);
    await session.getByText('Renamed while list is unavailable', { exact: true }).waitFor(wait);
    assert.deepEqual(errors, []);
    console.log('Rename session: authoritative new title appears without a redundant listing');
  } finally {
    await page.close();
  }
}

export async function checkDeleteAfterListingFailure(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich`);
    const session = page.locator('#session-list [data-session="fixture-hello"]');
    await session.focus(wait);
    await page.keyboard.press('Delete');
    await page.evaluate(() => { window.uiFixture.listError = 'Fixture list unavailable after delete'; });
    await page.locator('#delete-session-go').click(wait);
    await session.waitFor({ state: 'detached', ...wait });
    await page.locator('html[data-view="new"]').waitFor(wait);
    assert.deepEqual(errors, []);
    console.log('Delete session: removed the acknowledged session even when a listing would fail');
  } finally {
    await page.close();
  }
}

export async function checkDeleteSessionWithDirtyCode(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich`);
    await openCode(page);
    await page.locator('.tree-row').filter({ hasText: 'README-with-a-long-filename.md' }).click(wait);
    const editor = page.getByRole('textbox', { name: 'File' });
    await editor.fill('Local edits not saved to the workspace yet', wait);
    await page.locator('#session-list [data-session="fixture-hello"]').focus(wait);
    await page.keyboard.press('Delete');
    const confirm = page.locator('dialog.confirm-delete');
    await confirm.getByRole('button', { name: 'Delete', exact: true }).click(wait);
    const unsaved = page.locator('dialog.unsaved');
    await unsaved.getByText('Unsaved changes', { exact: true }).waitFor(wait);
    assert.equal(await page.evaluate(() => window.uiFixture.calls.filter(call => call.command === 'delete_session').length), 0);
    await unsaved.getByRole('button', { name: 'Cancel', exact: true }).click(wait);
    await confirm.getByRole('button', { name: 'Cancel', exact: true }).click(wait);
    assert.equal(await editor.inputValue(), 'Local edits not saved to the workspace yet');
    console.log('Delete session: checks unsaved Code edits before deleting an active session');
  } finally {
    await page.close();
  }
}

export async function checkQuestionWhileSending(browser, port) {
  const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich&live`);
    const draft = page.getByRole('textbox', { name: 'Follow-up message' });
    await draft.waitFor(wait);
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 9, type: 'question', question: 'Choose a sample value', choices: [{ label: 'Value A' }] });
      fixture.emit({ seq: 10, type: 'finish', status: 'yielded' });
      fixture.onSend = () => new Promise((_resolve, reject) => {
        fixture.failSend = () => reject(new Error('Fixture send failed'));
      });
    });
    const question = page.getByRole('button', { name: 'Value A', exact: true });
    await question.waitFor(wait);
    await draft.fill('An independent follow-up');
    await page.locator('#send-followup').click(wait);
    await page.waitForFunction(() => window.uiFixture.failSend);
    await question.click(wait);
    await page.evaluate(() => window.uiFixture.failSend());
    await page.getByText('Fixture send failed', { exact: false }).waitFor(wait);
    assert.equal(await question.isEnabled(), true, 'Question stayed disabled even though the other send failed');
    assert.equal(await page.evaluate(() => window.uiFixture.calls.filter(call => call.command === 'send_message').length), 1);
    console.log('Question choice: remains usable after a competing send fails');
  } finally {
    await page.close();
  }
}

export async function checkSettingsDraftDuringSave(browser, port) {
  for (const id of ['system-prompt', 'global-instructions', 'skill-file']) {
    const page = await browser.newPage({ viewport, reducedMotion: 'reduce' });
    try {
      await page.goto(`http://127.0.0.1:${port}/?rich`);
      await page.locator('#open-settings').click(wait);
      const editor = page.locator(`#${id}`);
      if (id === 'skill-file') await page.locator('[data-skill=ui-review]').click(wait);
      await editor.waitFor(wait);
      await page.waitForFunction(() => window.uiFixture.calls.filter(call => call.command === 'instructions').length === 2);
      await page.evaluate(() => {
        const fixture = window.uiFixture;
        fixture.onSaveSetting = () => new Promise(resolve => { fixture.finishSaveSetting = resolve; });
      });
      const reads = id === 'skill-file' ? 'skill_file' : 'instructions';
      const count = () => page.evaluate((command) => window.uiFixture.calls.filter(call => call.command === command).length, reads);
      const before = await count();
      await editor.fill('Older text being saved');
      await editor.press('Control+s');
      await page.waitForFunction(() => window.uiFixture.finishSaveSetting);
      await editor.fill('Newer draft typed while saving');
      await page.evaluate(() => window.uiFixture.finishSaveSetting());
      await page.waitForFunction(({ command, before }) => window.uiFixture.calls.filter(call => call.command === command).length > before, { command: reads, before });
      await page.evaluate(() => new Promise(requestAnimationFrame));
      assert.equal(await editor.inputValue(), 'Newer draft typed while saving', 'Save completion erased a newer Settings draft');
    } finally {
      await page.close();
    }
  }
  console.log('Settings: prompt, instructions and skills preserve text typed while an older save finishes');
}
