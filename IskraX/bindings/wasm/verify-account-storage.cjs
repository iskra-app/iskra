const assert = require('node:assert/strict');
const path = require('node:path');
const { chromium } = require(process.argv[2]);

(async () => {
  const browser = await chromium.launch({ executablePath: process.argv[3] });
  try {
    const context = await browser.newContext();
    const origin = 'http://127.0.0.1';
    await context.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== origin) return route.abort();
      if (url.pathname === '/') return route.fulfill({ contentType: 'text/html', body: '<!doctype html>' });
      if (url.pathname === '/account-storage.mjs') {
        return route.fulfill({
          contentType: 'text/javascript',
          path: path.join(__dirname, 'account-storage.mjs'),
        });
      }
      return route.abort();
    });
    const first = await context.newPage();
    const second = await context.newPage();
    await Promise.all([first.goto(origin), second.goto(origin)]);
    for (const page of [first, second]) {
      await page.evaluate(async () => {
        const { AccountStorage } = await import('/account-storage.mjs');
        globalThis.storage = await AccountStorage.open('iskra-proof');
      });
    }

    const account = 'a'.repeat(64);
    const store = (page, revision, text) => page.evaluate(
      ({ account, revision, text }) => globalThis.storage.store(account, revision, new TextEncoder().encode(text)),
      { account, revision, text },
    );
    assert.equal(await store(first, 0, 'synthetic data'), true);
    assert.equal(await second.evaluate(async id => {
      const restored = await globalThis.storage.load(id);
      return new TextDecoder().decode(restored.bytes);
    }, account), 'synthetic data');
    const concurrent = await Promise.all([store(first, 1, 'one'), store(second, 1, 'two')]);
    assert.equal(concurrent.filter(Boolean).length, 1);
    assert.equal(await first.evaluate(async id => (await globalThis.storage.load(id)).version, account), 2);

    assert.equal(await first.evaluate(async id => {
      const open = indexedDB.open('iskra-proof');
      const db = await new Promise((resolve, reject) => {
        open.onsuccess = () => resolve(open.result);
        open.onerror = () => reject(open.error);
      });
      const copy = 'b'.repeat(64);
      const tx = db.transaction(['keys', 'snapshots'], 'readwrite');
      const keys = tx.objectStore('keys');
      const snapshots = tx.objectStore('snapshots');
      const key = keys.get(id);
      const value = snapshots.get(id);
      let nonExtractable = false;
      key.onsuccess = () => {
        nonExtractable = key.result.extractable === false;
        keys.add(key.result, copy);
      };
      value.onsuccess = () => snapshots.add(value.result, copy);
      await new Promise((resolve, reject) => {
        tx.oncomplete = resolve;
        tx.onabort = () => reject(tx.error);
      });
      db.close();
      try {
        await globalThis.storage.load(copy);
        return false;
      } catch (error) {
        return nonExtractable && error.name === 'OperationError';
      }
    }, account), true);

    await first.evaluate(() => globalThis.storage.close());
    await first.reload();
    assert.equal(await first.evaluate(async id => {
      const { AccountStorage } = await import('/account-storage.mjs');
      const reopened = await AccountStorage.open('iskra-proof');
      return (await reopened.load(id)).version;
    }, account), 2);
    console.log(`Chromium ${browser.version()}: account storage CAS, reopen and binding passed`);
  } finally {
    await browser.close();
  }
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
