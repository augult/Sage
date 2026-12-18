import assert from 'node:assert/strict';

const frame = (page) => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const position = (page) => page.locator('.timeline-scroll').evaluate((scroll) => ({
  top: scroll.scrollTop,
  remaining: scroll.scrollHeight - scroll.clientHeight - scroll.scrollTop,
  detailTop: scroll.querySelector('.row.is-thought button').getBoundingClientRect().top,
}));

export async function checkChatStability(browser, port) {
  for (const [width, height] of [[940, 600], [1366, 768], [1920, 1080]]) {
    const page = await browser.newPage({ viewport: { width, height }, reducedMotion: width === 1366 ? 'no-preference' : 'reduce' });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    try {
      await page.goto(`http://127.0.0.1:${port}/?view=session&live&scheme=dark`);
      await page.locator('.timeline .user-text').waitFor();
      await page.evaluate(() => {
        const fixture = window.uiFixture;
        fixture.emit({ type: 'turn_start', seq: 3, ts: Date.now(), turn: 1 });
        fixture.emit({
          type: 'delta', seq: 4, turn: 1, channel: 'reasoning',
          text: Array.from({ length: 60 }, (_, i) => `Review line ${i + 1}: compare its position with the previous screen.`).join('\n'),
        });
      });
      await page.locator('button.work-toggle').click();
      const detail = page.locator('.row.is-thought button.row-line');
      await detail.click();
      const jump = page.getByRole('button', { name: 'Jump to the end' });
      const thought = page.locator('.row.is-thought .stream-text');
      await thought.waitFor({ timeout: 5000 });
      await thought.evaluate(async (el) => { await Promise.all(el.closest('.work').getAnimations({ subtree: true }).filter(animation => animation.effect.getTiming().iterations !== Infinity).map(animation => animation.finished)); });
      const before = await position(page);
      assert.ok(before.remaining > 200, `${width}×${height}: tall detail did not produce enough scroll range`);
      await page.evaluate(() => window.uiFixture.emit({ type: 'delta', seq: 5, turn: 1, channel: 'reasoning', text: ' Verified.' }));
      await frame(page);
      assert.ok((await thought.textContent()).endsWith('Verified.'));
      const after = await position(page);
      assert.equal(after.top, before.top, `${width}×${height}: a new token scrolled an opened detail`);
      assert.equal(after.detailTop, before.detailTop, `${width}×${height}: an opened detail moved`);

      await jump.waitFor({ timeout: 5000 });
      await jump.click();
      await frame(page);
      assert.ok((await position(page)).remaining < 2, 'Jump to the end does not reach the bottom');
      await page.evaluate(() => window.uiFixture.emit({ type: 'delta', seq: 6, turn: 1, channel: 'reasoning', text: '\nNew line that increases the detail height.' }));
      await frame(page);
      assert.ok((await position(page)).remaining < 2, 'Jump to the end does not resume following');

      const box = await page.locator('.timeline-scroll').boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.mouse.wheel(0, -180);
      await jump.waitFor({ timeout: 5000 });
      const scrolled = await position(page);
      assert.ok(scrolled.remaining >= 140, 'Wheel did not scroll away from the end');
      await page.evaluate(() => window.uiFixture.emit({ type: 'delta', seq: 7, turn: 1, channel: 'reasoning', text: '\nAnother new line.' }));
      await frame(page);
      assert.equal((await position(page)).top, scrolled.top, 'A manually chosen scroll position moved');

      await page.goto(`http://127.0.0.1:${port}/?rich&view=session&scheme=dark`);
      const draft = page.locator('#followup');
      const text = 'Please review the interface and summarize the three most important changes. Include what you observed at each window size and why it matters for someone following a long conversation.';
      await draft.fill(text);
      await page.evaluate(() => document.fonts.ready);
      await frame(page);
      const size = () => draft.evaluate((el) => ({ width: el.clientWidth, height: el.clientHeight, needed: el.scrollHeight }));
      const initial = await size();
      assert.equal(initial.height, initial.needed);
      const inspector = page.getByRole('button', { name: 'Show inspector', exact: true });
      await inspector.click();
      await frame(page);
      const narrower = await size();
      assert.equal(narrower.height, narrower.needed, `${width}×${height}: opening inspector clips the draft`);
      if (width === 940) {
        assert.ok(narrower.width < initial.width && narrower.height > initial.height, 'Small window did not rewrap the draft');
      }
      assert.equal(await draft.inputValue(), text);
      await page.getByRole('button', { name: 'Hide inspector', exact: true }).click();
      await frame(page);
      assert.equal((await size()).height, initial.height, 'Closing inspector leaves dead space under the draft');

      // Change width without using either pane button, including while an overlong draft is focused.
      const capped = text.repeat(12);
      await draft.fill(capped);
      await draft.evaluate((el) => el.setSelectionRange(10, 25));
      assert.ok((await size()).needed > 160);
      await page.setViewportSize({ width: width === 940 ? 1920 : 940, height });
      await frame(page);
      const selection = await draft.evaluate((el) => [el.selectionStart, el.selectionEnd, document.activeElement === el]);
      assert.deepEqual(selection, [10, 25, true]);
      assert.equal((await size()).height, 160, 'Long draft no longer obeys its height cap after resizing');
      assert.equal(await draft.inputValue(), capped);
      assert.deepEqual(errors, []);
      console.log(`Chat stability ${width}×${height}: live detail stays put, follow resumes, and draft fits after pane/window resize`);
    } finally {
      await page.close();
    }
  }
}
