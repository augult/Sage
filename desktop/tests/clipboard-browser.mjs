import assert from 'node:assert/strict';

// Some native webviews disallow the Clipboard API but still support copying a DOM selection.
export async function checkClipboard(browser, port) {
  const page = await browser.newPage({ viewport: { width: 940, height: 600 }, reducedMotion: 'reduce' });
  try {
    await page.addInitScript(() => {
      Object.defineProperty(navigator.clipboard, 'writeText', { value: () => Promise.reject(new DOMException('Denied', 'NotAllowedError')) });
      window.fixtureCopies = [];
      document.execCommand = (command) => {
        const area = document.querySelector('textarea.offscreen');
        window.fixtureCopies.push({ command, selected: area.value.slice(area.selectionStart, area.selectionEnd) });
        if (window.fixtureCopies.length === 2) throw new Error('Copy not supported');
        return true;
      };
    });
    await page.goto(`http://127.0.0.1:${port}/?view=session`);
    const message = page.locator('.timeline section.msg.user').first();
    const copy = message.getByRole('button', { name: 'Copy', exact: true });
    await copy.focus();
    // Preserve a backwards selection too, so extending it from the keyboard still works.
    const offset = await message.locator('.user-text').evaluate((el) => {
      const node = el.firstChild;
      const offset = node.textContent.length;
      getSelection().setBaseAndExtent(node, offset, node, 0);
      return offset;
    });
    for (let attempt = 1; attempt <= 2; attempt++) {
      await page.keyboard.press('Enter');
      await page.waitForFunction((count) => window.fixtureCopies.length === count, attempt);
      const state = await copy.evaluate((el) => {
        const selection = getSelection();
        return {
          focused: el === document.activeElement,
          temporary: document.querySelectorAll('textarea.offscreen').length,
          selected: selection.toString(),
          anchor: selection.anchorOffset,
          focus: selection.focusOffset,
          calls: window.fixtureCopies,
        };
      });
      assert.equal(state.focused, true, 'copy fallback dropped keyboard focus');
      assert.equal(state.temporary, 0, 'copy fallback left its temporary textarea behind');
      assert.deepEqual(state.calls.at(-1), { command: 'copy', selected: 'Hello' });
      assert.equal(state.selected, 'Hello');
      assert.equal(state.anchor, offset);
      assert.equal(state.focus, 0);
    }
    const draft = await page.locator('#followup').evaluate(async (el) => {
      const { copyText } = await import('/js/dom.js');
      el.value = 'An unfinished draft';
      el.focus();
      el.setSelectionRange(3, 13, 'backward');
      await copyText('Text to copy without disturbing the draft');
      return {
        focused: document.activeElement === el,
        start: el.selectionStart,
        end: el.selectionEnd,
        direction: el.selectionDirection,
        value: el.value,
      };
    });
    assert.deepEqual(draft, { focused: true, start: 3, end: 13, direction: 'backward', value: 'An unfinished draft' });
    console.log('Clipboard: fallback preserves keyboard focus and selection on success and failure');
  } finally {
    await page.close();
  }
}
