import { defineJourney } from '@dorsk/journey';

/**
 * Pages are reached by having the user click the page switcher: `settings-goto`
 * is on the wide list and on the narrow tab strip, exactly one of which is ever
 * visible, so one step serves both widths. Each content step still declares its
 * `route` — a no-op once the click arrived, and the fallback if it did not.
 */
const APPEARANCE = '/settings/appearance';
const HELP = '/help';
const SESSIONS = '/settings/sessions';
const PRIVACY = '/settings/privacy';
const hop = (page: string) => ({
	css: `.toc [data-journey="settings-nav"][data-journey-key="${page}"], .tabs [data-journey="settings-tab"][data-journey-key="${page}"]`
});

export default defineJourney({
	id: 'settings-tour',
	title: { en: 'Tune how agents behave', fr: 'Régler le comportement des agents' },
	description: { en: 'Settings cover the look of the app, how sessions run, and what never leaves the machine.', fr: 'Les réglages couvrent l’apparence de l’application, l’exécution des sessions et ce qui ne quitte jamais la machine.' },
	route: APPEARANCE,
	variants: { viewport: ['desktop', 'mobile'], theme: ['dark'] },
	level: 'checked',
	steps: [
		{
			id: 'theme',
			route: APPEARANCE,
			target: 'theme',
			say: {
				title: { en: 'Start with the one you will look at all day', fr: 'Commencez par celui que vous regarderez toute la journée' },
				body: { en: 'Pick a theme, or let it follow the system so it turns dark when your desktop does. Every setting on these pages saves itself the moment you change it — there is no Save button anywhere in Settings.', fr: 'Choisissez un thème, ou laissez-le suivre le système pour qu’il passe en sombre avec votre bureau. Chaque réglage de ces pages s’enregistre dès que vous le changez — il n’y a aucun bouton Enregistrer dans les Réglages.' }
			},
			expect: [{ visible: 'theme' }],
			capture: 'theme'
		},
		{
			id: 'language',
			target: 'language',
			say: {
				title: { en: 'The interface language', fr: 'La langue de l’interface' },
				body: { en: 'Switching it re-draws the app immediately, including a guide you happen to have open — this one will follow you into French mid-sentence if you try it.', fr: 'En changer redessine l’application immédiatement, y compris un guide ouvert — celui-ci vous suivra en anglais au milieu d’une phrase si vous essayez.' }
			},
			expect: [{ visible: 'language' }],
			capture: 'language'
		},
		{
			id: 'to-sessions',
			target: hop('sessions'),
			do: { kind: 'click' },
			guide: 'next',
			say: {
				title: { en: 'Settings are a few pages, one per area', fr: 'Les réglages : quelques pages, une par domaine' },
				body: { en: 'Appearance, Layout, Accounts, Sessions, Context & privacy, Notifications & Voice, Plugins, About — and Instance for admins. The highlighted switcher is how you move between them: a list beside the page on a wide screen, a strip of tabs along the top on a narrow one. Pick “Sessions” from it, not from the app’s own nav.', fr: 'Apparence, Disposition, Comptes, Sessions, Contexte et confidentialité, Notifications et voix, Plugins, À propos — et Instance pour les admins. Le sélecteur en surbrillance permet de passer de l’une à l’autre : une liste à côté de la page sur grand écran, une rangée d’onglets en haut sur écran étroit. Choisissez « Sessions » dedans, pas dans la navigation de l’application.' }
			}
		},
		{
			id: 'sessions',
			route: SESSIONS,
			target: 'setting[auto-resume]',
			say: {
				title: { en: 'Defaults for every run', fr: 'Les valeurs par défaut de chaque exécution' },
				body: { en: 'This page decides how sessions start and behave before you touch one — launch profiles, follow-ups, archiving, and this one: whether a dropped connection silently resumes the run or leaves it for you to notice.', fr: 'Cette page décide du lancement et du comportement des sessions avant toute intervention — profils de lancement, relances, archivage, et ceci : si une connexion perdue reprend l’exécution en silence ou vous laisse le constater.' }
			},
			expect: [{ visible: 'setting[auto-resume]' }],
			capture: 'sessions'
		},
		{
			id: 'harness',
			route: SESSIONS,
			target: 'harness-mode',
			say: {
				title: { en: 'The single most consequential setting', fr: 'Le réglage le plus lourd de conséquences' },
				body: { en: 'How much rope an agent gets: whether it asks before each action, or edits and runs commands on its own. Loosen it and agents finish far more without you — and can do far more damage unattended. Decide it deliberately.', fr: 'La latitude laissée à un agent : demander avant chaque action, ou modifier et exécuter des commandes seul. En l’assouplissant, les agents terminent bien plus sans vous — et peuvent faire bien plus de dégâts sans surveillance. Décidez-en délibérément.' }
			},
			expect: [{ visible: 'harness-mode' }],
			capture: 'execution'
		},
		{
			id: 'patterns',
			route: PRIVACY,
			target: 'redact-patterns',
			say: {
				title: { en: 'Secrets never reach the transcript', fr: 'Les secrets n’atteignent jamais la transcription' },
				body: { en: 'Anything matching these patterns is redacted before a transcript is stored, so a key pasted into a prompt does not end up in the history. Add the shapes only you would recognise — your own token prefixes, internal hostnames.', fr: 'Tout ce qui correspond à ces motifs est masqué avant l’enregistrement d’une transcription : une clé collée dans une instruction ne finit pas dans l’historique. Ajoutez les formes que vous seul reconnaissez — vos préfixes de jetons, vos noms d’hôtes internes.' }
			},
			expect: [{ visible: 'redact-patterns' }],
			capture: 'privacy'
		},
		{
			id: 'to-guides',
			target: hop('about'),
			do: { kind: 'click' },
			guide: 'next',
			say: {
				title: { en: 'One page left', fr: 'Reste une page' },
				body: { en: 'Pick “About” from the highlighted switcher: version, diagnostics, and the way to the guides.', fr: 'Choisissez « À propos » dans le sélecteur en surbrillance : version, diagnostics, et le chemin vers les guides.' }
			}
		},
		{
			id: 'open-help',
			target: 'open-help',
			do: { kind: 'click' },
			guide: 'next',
			say: {
				title: { en: 'Guides live on their own page', fr: 'Les guides ont leur propre page' },
				body: { en: 'Help & guides is also in your user menu, top right. Settings only keeps the button that resets your progress.', fr: 'Aide et guides est aussi dans votre menu utilisateur, en haut à droite. Les réglages ne gardent que le bouton qui remet votre progression à zéro.' }
			}
		},
		{
			id: 'guides',
			route: HELP,
			target: 'guide[welcome]',
			say: {
				title: { en: 'Every guide lives here', fr: 'Tous les guides vivent ici' },
				body: { en: 'This page is the curriculum: what each guide teaches, what it is worth, and what is still locked. Replay any of them whenever you like — nothing here changes your instance. There is more than what we walked; accounts, notifications, plugins and the admin Instance page are all worth a look once you are running.', fr: 'Cette page est le programme : ce que chaque guide enseigne, sa valeur, et ce qui reste verrouillé. Rejouez-en un quand vous voulez — rien ici ne modifie votre instance. Il y a plus que ce que nous avons parcouru ; comptes, notifications, extensions et la page d’administration Instance méritent un coup d’œil une fois lancé.' }
			},
			expect: [{ visible: 'guide[welcome]' }],
			capture: 'guides'
		}
	]
});
