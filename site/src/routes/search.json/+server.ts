import { json } from '@sveltejs/kit';
import { searchIndex } from '#lib/docs.server.ts';

export const prerender = true;
export const trailingSlash = 'never';
export const GET = () => json(searchIndex());
