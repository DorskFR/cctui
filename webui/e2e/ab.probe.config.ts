// Temporary, session 6: the same suite with service workers as before.
import base from '../playwright.config';
export default { ...base, testDir: '.', use: { ...base.use, serviceWorkers: process.env.AB_SW as 'allow' | 'block' } };
