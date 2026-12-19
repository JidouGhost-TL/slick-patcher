import { defineConfig } from '@playwright/test';
export default defineConfig({
  testDir: './web/browser', testMatch: '*.spec.mjs', timeout: 30000,
  use: { baseURL: 'http://127.0.0.1:4173' },
  projects: [{ name: 'chromium', use: { browserName: 'chromium' } },
             { name: 'firefox', use: { browserName: 'firefox' } }],
  webServer: { command: 'node web/browser/server.mjs', url: 'http://127.0.0.1:4173', reuseExistingServer: false },
});
