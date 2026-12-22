// Composing a follow-up includes its text, files and skills.
import assert from 'node:assert/strict';

const wait = { timeout: 5000 };

export async function checkFollowupDraftParts(browser, port) {
  for (const outcome of ['sent', 'failed']) {
    const page = await browser.newPage({ reducedMotion: 'reduce' });
    try {
      await page.goto(`http://127.0.0.1:${port}/?view=session&rich&live`);
      const box = page.getByRole('textbox', { name: 'Follow-up message' });
      const settings = page.locator('#open-settings');
      const session = page.locator('#session-list [data-session="fixture-hello"]');
      const send = page.getByRole('button', { name: 'Send', exact: true });
      const file = (name) => page.getByRole('button', { name: `Remove ${name}`, exact: true });
      const skill = file('Review interface accessibility and responsive layouts');
      const attach = (path) => page.getByRole('button', { name: 'Attach files', exact: true })
        .evaluate((button, path) => button.dispatchEvent(new CustomEvent('attach', { detail: [path] })), path);

      await box.fill('/ui-review Send a full draft', wait);
      await skill.waitFor(wait);
      await attach('/home/user/Novel/first.txt');
      await settings.click();
      await session.click();
      await box.waitFor(wait);
      assert.equal(await file('first.txt').count(), 1, 'Changing views discarded the attached file');
      await skill.waitFor(wait);
      assert.equal(await box.inputValue(), 'Send a full draft');

      await page.evaluate(() => {
        const fixture = window.uiFixture;
        fixture.onSend = () => new Promise((resolve, reject) => {
          fixture.finishSend = resolve;
          fixture.failSend = () => reject(new Error('Fixture blocked the send'));
        });
      });
      await send.click(wait);
      await page.waitForFunction(() => window.uiFixture.finishSend);
      const args = await page.evaluate(() => window.uiFixture.calls.find(call => call.command === 'send_message').args);
      assert.deepEqual(args.files, ['/home/user/Novel/first.txt']);
      assert.deepEqual(args.skills, ['ui-review']);
      await settings.click();
      await session.click();
      await box.fill('Next message', wait);
      await attach('/home/user/Novel/later.txt');
      if (outcome === 'failed') {
        await page.evaluate(() => window.uiFixture.failSend());
        await page.getByText('Fixture blocked the send', { exact: false }).waitFor(wait);
      } else {
        await page.evaluate(() => {
          const fixture = window.uiFixture;
          fixture.emit({ seq: 9, type: 'user', text: 'Send a full draft', skills: ['ui-review'], files: ['/home/user/Novel/first.txt'], ts: Date.now() });
          fixture.emit({ seq: 10, type: 'finish', status: 'yielded' });
          fixture.finishSend();
        });
        await page.getByText('Send a full draft', { exact: true }).waitFor(wait);
        await file('first.txt').waitFor({ state: 'detached', ...wait });
      }
      assert.equal(await send.isEnabled(), true);
      assert.equal(await file('first.txt').count(), outcome === 'sent' ? 0 : 1);
      assert.equal(await skill.count(), outcome === 'sent' ? 0 : 1);
      assert.equal(await file('later.txt').count(), 1);
      assert.equal(await box.inputValue(), 'Next message');
    } finally {
      await page.close();
    }
  }
  console.log('Follow-up draft: files and skills survive navigation; only sent selections clear after success');
}

export async function checkQuestionKeepsComposer(browser, port) {
  const page = await browser.newPage({ reducedMotion: 'reduce' });
  try {
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich&question`);
    const box = page.getByRole('textbox', { name: 'Follow-up message' });
    await box.fill('/ui-review Unsent draft', wait);
    const skill = page.getByRole('button', { name: 'Remove Review interface accessibility and responsive layouts' });
    await skill.waitFor(wait);
    await page.locator('#attach').evaluate((button) => button.dispatchEvent(new CustomEvent('attach', { detail: ['/fixture/note.txt'] })));
    await page.locator('.question-choice').click(wait);
    const args = await page.evaluate(() => window.uiFixture.calls.find((call) => call.command === 'send_message').args);
    assert.deepEqual(args.files, []);
    assert.deepEqual(args.skills, []);
    assert.deepEqual(args.changes, {});
    assert.equal(await box.inputValue(), 'Unsent draft');
    assert.equal(await page.getByRole('button', { name: 'Remove note.txt' }).count(), 1);
    assert.equal(await skill.count(), 1);
  } finally { await page.close(); }
}
