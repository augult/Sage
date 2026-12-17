// Uses a synthetic recognizer: no microphone or speech service.
import assert from 'node:assert/strict';

export async function checkDictationEdits(browser, port) {
  const page = await browser.newPage();
  try {
    await page.addInitScript(() => {
      window.SpeechRecognition = class {
        start() { window.recognizer = this; }
        stop() {}
        abort() { this.aborted = true; }
      };
    });
    await page.goto(`http://127.0.0.1:${port}/`);
    const task = page.getByRole('textbox', { name: 'Task', exact: true });
    const button = page.locator('#dictate');
    const say = (transcript) => page.evaluate((transcript) => {
      window.recognizer.onresult?.({ results: [[{ transcript }]] });
    }, transcript);
    await task.fill('Prefix replace suffix');
    await task.evaluate((box) => box.setSelectionRange(7, 14));
    await button.click();
    await say('Interim');
    assert.equal(await task.inputValue(), 'Prefix Interim suffix');
    await say('Updated ');
    assert.equal(await task.inputValue(), 'Prefix Updated suffix', 'Recognition should replace its own interim result');

    await task.fill('New text typed while dictating');
    await say('Stale transcript');
    assert.equal(await task.inputValue(), 'New text typed while dictating', 'A queued speech update overwrote typed text');
    assert.equal(await page.evaluate(() => window.recognizer.aborted), true);
    assert.equal(await button.getAttribute('aria-pressed'), 'false');

    // Stop on navigation; an already queued event should not write into the detached composer.
    await button.click();
    await page.locator('#open-settings').click();
    assert.equal(await page.evaluate(() => window.recognizer.aborted), true);
    await say('Late transcript');
    await page.locator('#new-session').click();
    assert.equal(await task.inputValue(), 'New text typed while dictating');
    console.log('Dictation: replaces its own interim text, not later edits; queued results ignored after cancel');
  } finally {
    await page.close();
  }
}
