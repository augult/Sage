import assert from 'node:assert/strict';

// Real mouse and keyboard on the production frontend. Override only synthetic IPC data.
const names = ['cleanup', 'debug', 'performance', 'security', 'tests', 'ui', 'story-outline', 'prose-edit', 'fiction-prose', 'characters'];
const skills = names.map((name) => ({ name, title: name, description: `About ${name}`, body: `# ${name}\n\nExample skill.\n`, source: 'user' }));
const titles = ['Revise the opening scene of the summer festival: chapter outlines', 'Revise the opening scene of the summer festival: final manuscript'];

export async function checkShellLayout(browser, port) {
  for (const [width, height] of [[940, 600], [1320, 860], [1920, 1080]]) {
    const page = await browser.newPage({ viewport: { width, height }, reducedMotion: 'reduce' });
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    try {
      await page.route('**/__fixture.js', async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, body: `${await response.text()}
          {
            const invoke = __TAURI__.core.invoke;
            const skills = ${JSON.stringify(skills)};
            const titles = ${JSON.stringify(titles)};
            const fixture = window.shellLayout = { saves: [] };
            __TAURI__.core.invoke = async (command, args) => {
              if (command === 'list_skills') return skills;
              if (command === 'skill_file') return skills.find((skill) => skill.name === args.name).body;
              if (command === 'set_defaults') {
                fixture.saves.push(args.effort);
                if (args.effort === 'low') await new Promise((resolve) => { fixture.finishFirstSave = resolve; });
              }
              const result = await invoke(command, args);
              if (command === 'app_state' && !fixture.saves.length) return { ...result, effort: 'high' };
              if (command === 'list_sessions') return titles.map((title, i) => ({ ...result[0], title, id: 'shell-' + i }));
              return result;
            };
          }` });
      });
      await page.goto(`http://127.0.0.1:${port}/?rich`);
      await page.locator('#task').waitFor();
      await page.evaluate(() => document.fonts.ready);

      const rows = page.locator('#session-list .session-item');
      const boundingLabels = await rows.locator('.session-title').evaluateAll((labels) => labels.map((label) => label.scrollWidth > label.clientWidth));
      assert.deepEqual(boundingLabels, [true, true], `${width}: fixture titles should be truncated`);
      const tooltip = page.locator('#ui-tooltip');
      await rows.first().hover();
      await tooltip.waitFor();
      assert.equal(await tooltip.textContent(), titles[0]);
      await rows.last().hover();
      await page.waitForFunction((title) => document.querySelector('#ui-tooltip')?.textContent === title, titles[1]);

      const task = page.locator('#task');
      const menu = page.locator('#task-commands');
      await task.fill('/');
      await menu.waitFor();
      await page.waitForFunction(() => document.querySelectorAll('#task-commands .menu-item').length === 11);
      const verifyMenu = () => menu.evaluate((el) => {
        const sheet = el.closest('#main').getBoundingClientRect();
        const popup = el.getBoundingClientRect();
        const highlighted = el.querySelector('.is-active');
        const row = highlighted.getBoundingClientRect();
        return {
          bounded: popup.top >= sheet.top && popup.bottom <= sheet.bottom,
          hit: highlighted.contains(document.elementFromPoint(row.left + 12, row.top + row.height / 2)),
        };
      });
      assert.deepEqual(await verifyMenu(), { bounded: true, hit: true }, `${width}: first slash command must be visible and clickable`);
      await task.press('ArrowUp');
      assert.deepEqual(await verifyMenu(), { bounded: true, hit: true }, `${width}: keyboard must scroll the last command into view`);
      if (width === 1320) {
        await page.setViewportSize({ width: 940, height: 600 });
        await page.waitForFunction(() => document.querySelector('#task-commands').clientHeight < 300);
        assert.deepEqual(await verifyMenu(), { bounded: true, hit: true }, 'resizing an open menu must preserve reachability');
        await page.setViewportSize({ width, height });
      }
      await task.press('Escape');
      await menu.waitFor({ state: 'hidden' });

      await page.locator('#open-settings').click();
      const high = page.locator('input[name="default-effort"][value="high"]');
      await high.focus();
      await page.evaluate(() => { window.shellLayout.before = document.querySelector('#settings-defaults'); });
      const scroll = await page.locator('.view-body').evaluate((el) => el.scrollTop);
      await page.keyboard.press('ArrowLeft');
      await page.waitForFunction(() => Boolean(window.shellLayout.finishFirstSave));
      await page.keyboard.press('ArrowLeft');
      await page.evaluate(() => window.shellLayout.finishFirstSave());
      await page.waitForFunction(() => window.shellLayout.before !== document.querySelector('#settings-defaults'));
      const selected = await page.locator('input[name="default-effort"]:checked').evaluate((el) => [el.value, document.activeElement === el]);
      assert.deepEqual(selected, ['ratchet', true], `${width}: latest effort saves and keeps focus`);
      assert.deepEqual(await page.evaluate(() => window.shellLayout.saves), ['low', 'ratchet']);
      assert.equal(await page.locator('.view-body').evaluate((el) => el.scrollTop), scroll, `${width}: redraw must preserve scroll`);
      await page.keyboard.press('Tab');
      assert.equal(await page.locator(':focus').getAttribute('id'), 'new-skill');

      const cleanup = page.locator('.skill-row[data-skill="cleanup"]');
      const debug = page.locator('.skill-row[data-skill="debug"]');
      await cleanup.focus();
      await page.keyboard.press('Enter');
      await page.locator('.skill-row[data-skill="cleanup"][aria-expanded="true"]').waitFor();
      assert.equal(await page.locator(':focus').getAttribute('data-skill'), 'cleanup');
      await page.keyboard.press('Enter');
      await page.locator('.skill-row[data-skill="cleanup"][aria-expanded="false"]').waitFor();
      assert.equal(await page.locator(':focus').getAttribute('data-skill'), 'cleanup');
      await page.keyboard.press('Enter');
      await page.locator('.skill-row[data-skill="cleanup"][aria-expanded="true"]').waitFor();
      await debug.scrollIntoViewIfNeeded();
      const { y } = await debug.boundingBox();
      await debug.click();
      await page.locator('.skill-row[data-skill="debug"][aria-expanded="true"]').waitFor();
      assert.equal(await cleanup.getAttribute('aria-expanded'), 'false');
      assert.equal(await page.locator('.skill-list > .editor-box').count(), 1);
      assert.equal(await page.locator(':focus').getAttribute('data-skill'), 'debug');
      assert.ok(Math.abs((await debug.boundingBox()).y - y) <= 1, `${width}: moving the editor must not move the clicked header`);
      assert.deepEqual(errors, [], `${width}: no frontend exceptions`);
      console.log(`${width}x${height}: shell layout, keyboard focus, and tooltips passed`);
    } finally {
      await page.close();
    }
  }
}
