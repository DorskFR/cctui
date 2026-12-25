import { page } from '#lib/docs.server.ts';
import { ORDER } from '#lib/nav.ts';

export const entries = () => ORDER.filter((slug) => slug !== 'index').map((slug) => ({ slug }));

export const load = ({ params }) => page(params.slug);
