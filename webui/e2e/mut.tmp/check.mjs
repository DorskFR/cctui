const m = await import('./settings.logic.ts');
// The rows of settings.logic.test.ts for the three cases taken out of the browser test.
for (const [fn, hash, want] of [
  ['movedInstanceHref', '#instance-users-list', '/settings/users'],
  ['movedInstanceHref', '#instance-dispatchers', '/settings/dispatchers'],
  ['hrefForHash', '#access', '/settings/users']])
  console.log(m[fn](hash) === want ? 'pass' : 'FAIL', fn, hash, m[fn](hash));
