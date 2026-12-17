import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './e2e',
  use: { browserName: 'firefox', baseURL: 'http://127.0.0.1:1420' },
  webServer: { command: 'npm run dev', url: 'http://127.0.0.1:1420', reuseExistingServer: false },
});
