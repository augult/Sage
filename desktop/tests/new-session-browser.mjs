// A native start can outlive the form that initiated it.
import assert from 'node:assert/strict';

const wait = { timeout: 5000 };
const started = '#session-list [data-session="fixture-started"]';

export async function checkStartDuringNavigation(browser, port) {
  const failures = [];
  for (const outcome of ['accepted-away', 'accepted-remounted', 'failed-remounted']) {
    const page = await browser.newPage({ reducedMotion: 'reduce' });
    try {
      await page.goto(`http://127.0.0.1:${port}/?rich`);
      const task = page.getByRole('textbox', { name: 'Task', exact: true });
      const start = page.getByRole('button', { name: 'Start', exact: true });
      const prompt = page.locator('#system-prompt');
      const attach = (path) => page.getByRole('button', { name: 'Attach files', exact: true })
        .evaluate((button, path) => button.dispatchEvent(new CustomEvent('attach', { detail: [path] })), path);
      await task.fill('/ui-review First draft', wait);
      await attach('/home/user/Novel/first.txt');
      await page.evaluate(() => {
        const fixture = window.uiFixture;
        fixture.onStart = () => new Promise((resolve, reject) => {
          fixture.finishStart = resolve;
          fixture.failStart = () => reject(new Error('Fixture could not start'));
        });
      });
      await start.click(wait);
      await page.waitForFunction(() => window.uiFixture.finishStart);
      await page.locator('#open-settings').click(wait);
      await prompt.waitFor(wait);
      if (outcome === 'accepted-away') {
        await prompt.fill('Changes that are not saved');
        await page.evaluate(() => window.uiFixture.finishStart());
        await page.locator(started).waitFor(wait);
        assert.equal(await page.locator('html').getAttribute('data-view'), 'settings', 'Accepted Start stole focus from Settings');
        assert.equal(await prompt.inputValue(), 'Changes that are not saved');
        continue;
      }

      await page.locator('#new-session').click(wait);
      await task.waitFor(wait);
      const disabledWhilePending = await start.isDisabled();
      // Use the real Enter shortcut for the checker, rather than a delay or private callback.
      if (outcome === 'accepted-remounted') {
        await task.fill('Newer draft');
        await attach('/home/user/Novel/later.txt');
      }
      await task.press('Enter');
      const count = await page.evaluate(() => window.uiFixture.calls.filter(call => call.command === 'start_session').length);
      assert.equal(count, 1, 'Return to New session enabled a duplicate Start');
      assert.equal(disabledWhilePending, true);
      assert.equal(await page.getByRole('button', { name: 'Remove first.txt' }).count(), 1);
      if (outcome === 'failed-remounted') {
        await page.evaluate(() => window.uiFixture.failStart());
        await page.getByText('Fixture could not start', { exact: false }).waitFor(wait);
        assert.equal(await task.inputValue(), 'First draft');
        assert.equal(await start.isEnabled(), true);
        assert.equal(await page.getByRole('button', { name: 'Remove first.txt' }).count(), 1);
        assert.equal(await page.getByRole('button', { name: 'Remove Review interface accessibility and responsive layouts' }).count(), 1);
      } else {
        await page.evaluate(() => window.uiFixture.finishStart());
        await page.locator(started).waitFor(wait);
        assert.equal(await task.inputValue(), 'Newer draft');
        assert.equal(await page.getByRole('button', { name: 'Remove first.txt' }).count(), 0);
        assert.equal(await page.getByRole('button', { name: 'Remove later.txt' }).count(), 1);
        assert.equal(await page.getByRole('button', { name: 'Remove Review interface accessibility and responsive layouts' }).count(), 0);
        assert.equal(await start.isEnabled(), true);
      }
    } catch (problem) {
      failures.push(new Error(`${outcome}: ${problem.message}`, { cause: problem }));
    } finally {
      await page.close();
    }
  }
  assert.deepEqual(failures.map(error => error.message), []);
  console.log('Start across navigation: no duplicates or focus theft; failures and newer drafts survive');
}
