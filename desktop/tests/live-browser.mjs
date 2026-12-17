// Run deliberately skipped mock IPC events through the production session view and store.
import assert from 'node:assert/strict';

export async function checkLive(browser, port) {
  const page = await browser.newPage({ viewport: { width: 940, height: 600 }, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&live`);
    await page.locator('.timeline .user-text').waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      // The first forwarded event is already after a gap. The missed start is durable;
      // the live-only delta has to follow it rather than disappear as an unknown turn.
      fixture.record({ seq: 3, type: 'turn_start', turn: 1, ts: Date.now() });
      fixture.emit({ seq: 4, type: 'delta', turn: 1, channel: 'content', text: 'Recovered stream' });
    });
    await page.getByText('Recovered stream', { exact: true }).waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      // Lose another packet after the first recovery's snapshot is already captured.
      fixture.onHistory = () => {
        delete fixture.onHistory;
        fixture.record({ seq: 7, type: 'model', turn: 1, content: 'Recovered second gap' });
        fixture.record({ seq: 8, type: 'finish', status: 'yielded' });
        fixture.emit({ seq: 8, type: 'finish', status: 'yielded' });
      };
      fixture.emit({ seq: 6, type: 'delta', turn: 1, channel: 'content', text: ' (catching up)' });
    });
    await page.getByText('Recovered second gap', { exact: true }).waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 9, type: 'user', text: 'Continue', ts: Date.now() });
      fixture.emit({ seq: 10, type: 'turn_start', turn: 2, ts: Date.now() });
      fixture.emit({ seq: 11, type: 'delta', turn: 2, channel: 'content', text: 'Second reply streaming' });
    });
    await page.getByText('Second reply streaming', { exact: true }).waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      // Miss a durable reply and fail the recovery once. Keep the existing timeline usable,
      // then recover the reply exactly once without advancing past it on the failed attempt.
      fixture.record({ seq: 12, type: 'model', turn: 2, content: 'Recovered final answer' });
      fixture.historyError = 'Fixture history unavailable';
      fixture.record({ seq: 13, type: 'finish', status: 'yielded' });
      fixture.emit({ seq: 13, type: 'finish', status: 'yielded' });
    });
    await page.getByText('Fixture history unavailable', { exact: false }).waitFor({ timeout: 5000 });
    assert.equal(await page.getByText('Second reply streaming', { exact: true }).count(), 1);
    // The error and its action are outside scrollback, where they stay visible while reading.
    assert.equal(await page.locator('#main > .session-sync').getByRole('alert').count(), 1);
    assert.equal(await page.locator('.timeline-scroll').getByRole('button', { name: 'Try again' }).count(), 0);
    await page.evaluate(() => { delete window.uiFixture.historyError; });
    await page.getByRole('button', { name: 'Try again', exact: true }).click();
    await page.getByText('Recovered final answer', { exact: true }).waitFor({ timeout: 5000 });
    assert.equal(await page.getByText('Recovered final answer', { exact: true }).count(), 1);
    assert.equal(await page.getByText('Fixture history unavailable', { exact: false }).isVisible(), false);
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 14, type: 'user', text: 'Start a check', ts: Date.now() });
      fixture.emit({ seq: 15, type: 'turn_start', turn: 3, ts: Date.now() });
      fixture.emit({ seq: 16, type: 'approval', turn: 3, id: 1, tool: 'read', summary: 'example.txt' });
    });
    const allow = page.getByRole('button', { name: 'Allow', exact: true });
    await allow.waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 17, type: 'approval_resolved', id: 1, allow: false });
      fixture.emit({ seq: 18, type: 'finish', status: 'budget' });
    });
    await allow.waitFor({ state: 'hidden', timeout: 5000 });
    assert.equal(await page.locator('#send-followup').isVisible(), true);
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 19, type: 'user', text: 'One more question' });
      fixture.emit({ seq: 20, type: 'turn_start', turn: 4 });
      fixture.emit({ seq: 21, type: 'model', turn: 4, content: 'An answer to copy', ms: 200 });
    });
    // Cache accounting arrives separately from the reply. It must not undo a user's text selection.
    const answer = page.getByText('An answer to copy', { exact: true });
    await answer.waitFor({ timeout: 5000 });
    await answer.evaluate((el) => window.getSelection().selectAllChildren(el));
    assert.equal(await page.evaluate(() => window.getSelection().toString()), 'An answer to copy');
    const selected = await page.evaluate(async () => {
      window.uiFixture.emit({ seq: 22, type: 'cache', turn: 4, verdict: 'hit', cached: 10, expected: 10 });
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      return window.getSelection().toString();
    });
    assert.equal(selected, 'An answer to copy', 'cache metadata replaced selected reply text');
    assert.deepEqual(errors, []);
    console.log('Live IPC: first and overlapping gaps plus failed catch-up recovered without dropping replies');
  } finally {
    await page.close();
  }
}

// A successful native start is authoritative even if a redundant list refresh would now fail.
export async function checkStart(browser, port) {
  const page = await browser.newPage({ viewport: { width: 940, height: 600 }, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  try {
    await page.goto(`http://127.0.0.1:${port}/`);
    await page.getByRole('textbox', { name: 'Task', exact: true }).waitFor({ timeout: 5000 });
    await page.evaluate(() => { window.uiFixture.listError = 'Fixture list unavailable after start'; });
    await page.getByRole('textbox', { name: 'Task', exact: true }).fill('Open the session just started');
    await page.getByRole('button', { name: 'Start', exact: true }).click();
    await page.locator('.timeline .user-text').getByText('Open the session just started', { exact: true }).waitFor({ timeout: 5000 });
    await page.locator('#session-list [data-session="fixture-started"]').waitFor({ timeout: 5000 });
    const starts = await page.evaluate(() => window.uiFixture.calls.filter(({ command }) => command === 'start_session').length);
    assert.equal(starts, 1);
    assert.deepEqual(errors, []);
    console.log('Start IPC: successful session opened without a redundant listing round trip');
  } finally {
    await page.close();
  }
}
