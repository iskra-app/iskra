const path = require('node:path');
const assert = require('node:assert/strict');
const { chromium } = require(process.argv[2]);
const assets = process.argv[3];
const executablePath = process.argv[4];

(async () => {
  const browser = await chromium.launch({ executablePath });
  try {
    const page = await browser.newPage();
    const origin = 'http://127.0.0.1';
    await page.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html>' });
      const types = {
        '/iskra_x_core.js': 'text/javascript',
        '/iskra_x_core_bg.wasm': 'application/wasm',
      };
      if (!Object.hasOwn(types, url.pathname)) return route.abort();
      return route.fulfill({ contentType: types[url.pathname], path: path.join(assets, url.pathname) });
    });
    await page.goto(origin);
    assert.equal(await page.evaluate(async () => {
      const core = await import('/iskra_x_core.js');
      await core.default();
      return core.verify_foundation();
    }), true);
    console.log(`Chromium ${browser.version()}: WASM policy vectors and MLS round-trips passed`);
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
