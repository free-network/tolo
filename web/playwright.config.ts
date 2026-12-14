// Browser ↔ CLI end to end. e2e/setup.ts starts a relay and rtc-nodes on loopback and builds
// the CLI; the page's node reaches the relay over /ws (`?bootstrap=`).
import { defineConfig } from '@playwright/test';

const PORT = 4329;

export default defineConfig({
  testDir: 'e2e',
  globalSetup: './e2e/setup.ts',
  timeout: 180_000,
  expect: { timeout: 60_000 },
  workers: 1,
  use: { baseURL: `http://127.0.0.1:${PORT}/tolo/`, acceptDownloads: true },
  projects: [{ name: 'chromium', use: { browserName: 'chromium' } }],
  webServer: {
    command: `npm run build && npx astro preview --ignore-lock --host 127.0.0.1 --port ${PORT}`,
    url: `http://127.0.0.1:${PORT}/tolo/`,
    reuseExistingServer: !process.env.CI,
  },
});
