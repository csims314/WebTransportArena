import { chromium } from 'playwright';

const browser = await chromium.launch();
const context = await browser.newContext({
  ignoreHTTPSErrors: true,
  viewport: { width: 660, height: 580 }
});
const page = await context.newPage();

try {
  await page.goto('https://localhost:8080', { waitUntil: 'networkidle' });

  // Join the default room
  await page.click('#joinBtn');
  await page.waitForTimeout(2000);

  // Focus canvas and move + shoot for an interesting screenshot
  await page.click('#canvas');
  await page.keyboard.down('d');
  await page.waitForTimeout(400);
  await page.keyboard.press(' ');
  await page.waitForTimeout(300);
  await page.keyboard.down('w');
  await page.keyboard.up('d');
  await page.waitForTimeout(400);
  await page.keyboard.press(' ');
  await page.waitForTimeout(300);
  await page.keyboard.up('w');
  await page.waitForTimeout(500);

  await page.screenshot({ path: 'screenshot.png' });
  console.log('Screenshot captured (game view)');
} catch (e) {
  // WebTransport may not work in CI — fall back to lobby screenshot
  console.warn('Game screenshot failed, capturing lobby:', e.message);
  try {
    await page.goto('https://localhost:8080', { waitUntil: 'networkidle' });
    await page.waitForTimeout(500);
    await page.screenshot({ path: 'screenshot.png' });
    console.log('Screenshot captured (lobby fallback)');
  } catch (e2) {
    console.error('Screenshot failed entirely:', e2.message);
    process.exit(1);
  }
}

await browser.close();
