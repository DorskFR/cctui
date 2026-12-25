/** The sidebar, and the order of the "next page" links. */
export const NAV: { label: string; slugs: string[] }[] = [
	{ label: 'Get started', slugs: ['index', 'about', 'install', 'enroll', 'first-session', 'accounts'] },
	{
		label: 'Use',
		slugs: [
			'sessions',
			'conversation',
			'permissions',
			'launching',
			'search',
			'harnesses',
			'subagents',
			'rooms',
			'usage',
			'context',
			'voice',
			'notifications',
			'appearance',
			'terminal-client',
			'plugins',
			'yubisashi'
		]
	},
	{
		label: 'Operate',
		slugs: [
			'configuration',
			'sign-in',
			'security',
			'updates',
			'kubernetes',
			'features',
			'linked-servers',
			'troubleshooting'
		]
	},
	{ label: 'Reference', slugs: ['architecture', 'cli', 'mcp-tools', 'api'] }
];

export const ORDER = NAV.flatMap((section) => section.slugs);
