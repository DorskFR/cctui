import { sections } from '#lib/docs.server.ts';

export const prerender = true;
export const trailingSlash = 'always';
export const load = () => ({ sections });
