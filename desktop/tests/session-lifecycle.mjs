// Closed transcripts remain readable; only an active turn needs a ticking clock.
import assert from 'node:assert/strict';

export async function checkArchivedQuestions(browser, port) {
  for (const closed of [false, true]) {
    const page = await browser.newPage();
    try {
      await page.goto(`http://127.0.0.1:${port}/?view=session&question${closed ? '&closed' : ''}`);
      const choice = page.getByRole('button', { name: 'Sample choice', exact: true });
      await choice.waitFor();
      assert.equal(await choice.isEnabled(), !closed, 'Only a writable session should offer a question choice');
      assert.equal(await page.getByRole('textbox', { name: 'Your answer' }).isVisible(), !closed);
      // Disabled choices cannot submit a follow-up even through native element.click().
      await choice.evaluate((button) => button.click());
      const sends = await page.evaluate(() => window.uiFixture.calls.filter((call) => call.command === 'send_message').length);
      assert.equal(sends, closed ? 0 : 1);
    } finally {
      await page.close();
    }
  }
  console.log('Archived questions: closed sessions remain read-only; resumable sessions can reply');
}

export async function checkIdleClock(browser, port) {
  const page = await browser.newPage();
  try {
    await page.clock.install();
    await page.goto(`http://127.0.0.1:${port}/?view=session&rich&live`);
    await page.locator('#followup').waitFor();
    await page.evaluate(() => {
      const main = document.querySelector('#main');
      const original = main.querySelectorAll.bind(main);
      window.uiFixture.clockReads = 0;
      main.querySelectorAll = (selector) => {
        if (selector === '[data-since]') window.uiFixture.clockReads++;
        return original(selector);
      };
    });
    await page.evaluate(() => {
      const fixture = window.uiFixture;
      fixture.emit({ seq: 9, type: 'user', text: 'Next task', ts: Date.now() });
      fixture.emit({ seq: 10, type: 'turn_start', turn: 2, ts: Date.now() });
    });
    const elapsed = page.locator('#main [data-since]').first();
    await elapsed.waitFor();
    const first = await elapsed.textContent();
    await page.clock.runFor(1200);
    assert.notEqual(await elapsed.textContent(), first, 'Live elapsed time must advance');
    await page.evaluate(() => window.uiFixture.emit({ seq: 11, type: 'finish', status: 'stopped' }));
    await elapsed.waitFor({ state: 'detached' });
    await page.evaluate(() => { window.uiFixture.clockReads = 0; });
    await page.clock.runFor(1200);
    const idle = await page.evaluate(() => window.uiFixture.clockReads);
    assert.equal(idle, 0, 'Finished session kept scanning its transcript for live clocks');
    console.log('Session clock: live elapsed time advanced; zero idle transcript scans in 1.2s');
  } finally {
    await page.close();
  }
}
