import { mkdir } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [webPath, outputPath] = process.argv.slice(2);
if (!webPath || !outputPath) {
  throw new Error('Usage: node capture-web.mjs PATH_TO_ISKRA_WEB OUTPUT_DIRECTORY');
}
const web = resolve(webPath);
const output = resolve(outputPath);
const url = 'http://localhost:4173';
const fixtureTime = new Date('2026-12-08T12:00:00Z');
const { chromium } = await import(pathToFileURL(join(web, 'node_modules/@playwright/test/index.mjs')));
const { openApp, openRoom, signInToDemo } = await import(pathToFileURL(join(web, 'tests/e2e/helpers.ts')));
await mkdir(output, { recursive: true });

const browser = await chromium.launch();
try {
  const viewports = [
    { name: 'desktop', viewport: { width: 1440, height: 900 }, hasTouch: false },
    { name: 'phone', viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true },
  ];
  for (const { name, ...viewport } of viewports) {
    const context = await browser.newContext({
      ...viewport,
      baseURL: url,
      locale: 'ru-RU',
      timezoneId: 'Europe/Moscow',
      serviceWorkers: 'block',
    });
    try {
      await context.route('**/*', (route) => {
        const origin = new URL(route.request().url()).origin;
        return origin === url ? route.continue() : route.abort();
      });
      const page = await context.newPage();
      await page.clock.setFixedTime(fixtureTime);
      await openApp(page);
      await page.getByRole('heading', { name: 'Где ваш аккаунт?' }).waitFor();
      await page.screenshot({ path: join(output, `web-${name}-signin.png`), animations: 'disabled' });
      await signInToDemo(page);
      await page.getByRole('link', { name: /^Выходные/ }).waitFor();
      await page.screenshot({ path: join(output, `web-${name}-rooms.png`), animations: 'disabled' });
      await openRoom(page, /^Выходные/);
      await page.getByText('Я — пирог', { exact: false }).first().waitFor();
      await page.screenshot({ path: join(output, `web-${name}-chat.png`), animations: 'disabled' });
    } finally {
      await context.close();
    }
  }
} finally {
  await browser.close();
}
