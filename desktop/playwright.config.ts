import { defineConfig } from '@playwright/test';

const requestedBrowser = process.env.HEY_TEST_BROWSER;
const browserName = requestedBrowser === 'webkit' || requestedBrowser === 'chromium' ? requestedBrowser : 'firefox';

export default defineConfig({
  testDir: './e2e',
  use: { browserName, baseURL: 'http://127.0.0.1:1420', trace: 'retain-on-failure' },
  webServer: { command: 'npm run dev', url: 'http://127.0.0.1:1420', reuseExistingServer: false },
});
