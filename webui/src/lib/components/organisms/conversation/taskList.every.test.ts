import { afterAll, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { TodoEntry } from '@bindings/TodoEntry';
import { drawerTodos, isTaskEvent, taskTodos } from './taskList';
import type { TodoItem } from './types';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

// A stored list is Claude's task list when one entry has an id; blank texts are left out, an unknown
// state is still to do. The live list shows when it is newer or no task list is stored. Every entry
// of blank and filled fields, alone and before one without an id.
it('shows the task list', () => {
	const texts: [string | null | undefined, string | undefined][] = [[undefined, undefined], [null, undefined], [' ', undefined], ['x ', 'x ']];
	const live: TodoItem[] = [{ content: 'live', status: 'pending' }];
	const other: TodoEntry = { content: 'o', status: 'pending' };
	for (const [raw, status] of [['completed', 'completed'], ['in_progress', 'in_progress'], ['pending', 'pending'], ['odd', 'pending']])
		for (const id of [undefined, null, '', '7'])
			for (const [description, d] of texts)
				for (const [owner, o] of texts)
					for (const [active_form, a] of texts)
						for (const [blocked_by, blockedBy] of [[undefined, undefined], [[], undefined], [['1', '2'], ['#1', '#2']]] as const)
							for (const more of [[], [other]]) {
								const entry = { content: 'c', status: raw, id, description, owner, active_form, blocked_by } as TodoEntry;
								const list = id ? [{ content: 'c', status, activeForm: a, blockedBy, id, description: d, owner: o }, ...more.map((e) => ({ content: e.content, status: e.status }))] : null;
								const stored = [entry, ...more];
								same(stored, taskTodos(stored), list);
								for (const now of [null, live]) for (const newer of [true, false]) same([stored, now, newer], drawerTodos(stored, now, newer), (!newer && list) || now);
							}
	for (const none of [null, undefined, []]) same(none, [taskTodos(none), drawerTodos(none, live, false)], [null, live]);
	settle();
});

// The steps of a task list are its two tools and the result that names a created task.
it('spots a step of the task list', () => {
	for (const type of ['tool_call', 'tool_result', 'text'])
		for (const tool of ['TaskCreate', 'TaskUpdate', 'TaskList', 'Bash'])
			for (const [output_summary, created] of [['Task #12 created successfully: x', true], [' \nTask #1 created successfully: ', true], ['Task # created successfully: x', false], ['x Task #1 created successfully: x', false], ['Updated task #1', false], ['', false]] as const)
				same([type, tool, output_summary], isTaskEvent({ type, tool, output_summary } as unknown as AgentEvent), (type === 'tool_call' && tool.length === 10) || (type === 'tool_result' && created));
	settle();
});
