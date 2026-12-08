// Run the generated web-target module with real browser Web Crypto.
const path = require('node:path');
const { chromium } = require(process.argv[2]);
const assets = process.argv[3];
const executablePath = process.argv[4];

async function run() {
  const browser = await chromium.launch({ executablePath });
  try {
    const page = await browser.newPage();
    const origin = 'http://127.0.0.1';
    await page.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== origin) return route.abort();
      switch (url.pathname) {
        case '/':
          return route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>Iskra Stage 0</title>' });
        case '/iskra_x_stage0_pq_mls.js':
          return route.fulfill({ contentType: 'text/javascript', path: path.join(assets, url.pathname) });
        case '/iskra_x_stage0_pq_mls_bg.wasm':
          return route.fulfill({ contentType: 'application/wasm', path: path.join(assets, url.pathname) });
        default:
          return route.abort();
      }
    });
    await page.goto(origin);
    await page.evaluate(async () => {
      const probe = await import('/iskra_x_stage0_pq_mls.js');
      await probe.default();
      probe.run_lifecycle();
      probe.run_admission_checks();
    });
    console.log(`Chromium ${browser.version()}: WASM lifecycle and admission passed`);
  } finally {
    await browser.close();
  }
}

run().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
