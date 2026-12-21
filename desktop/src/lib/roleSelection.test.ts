/**
 * Pure tests of the role-selector state transition (issue #3543). Results
 * from the real server are covered in configClient.test.ts.
 */
import { describe, expect, it } from 'vitest';
import { CONFIG_CHANGED_MESSAGE, type ConfigWriteResult } from './configClient';
import { ROLE_CHANGE_FAILED, roleChangeOutcome, tauriRoleChangeOutcome } from './roleSelection';

const serverConfig = { selected_role: 'Reviewer', roles: { Reviewer: { theme: 'lumen' } } };

describe('roleChangeOutcome', () => {
	it('applies the config the server saved and clears the notice', () => {
		const result: ConfigWriteResult = { kind: 'saved', config: serverConfig, etag: '"t1"' };
		expect(roleChangeOutcome(result)).toEqual({
			kind: 'apply',
			config: serverConfig,
			etag: '"t1"',
			notice: '',
		});
	});

	it('on a 412 conflict applies the reloaded server config, not the requested role', () => {
		const result: ConfigWriteResult = {
			kind: 'conflict',
			message: CONFIG_CHANGED_MESSAGE,
			config: serverConfig,
			etag: '"t2"',
		};
		const outcome = roleChangeOutcome(result);
		expect(outcome).toEqual({
			kind: 'apply',
			config: serverConfig,
			etag: '"t2"',
			notice: CONFIG_CHANGED_MESSAGE,
		});
	});

	it('on any error reloads the persisted config and reports why', () => {
		for (const status of [0, 400, 401, 403, 428, 500]) {
			const result: ConfigWriteResult = { kind: 'error', status, message: `failure ${status}` };
			expect(roleChangeOutcome(result)).toEqual({
				kind: 'reload',
				notice: `${ROLE_CHANGE_FAILED}: failure ${status}`,
			});
		}
	});
});

describe('tauriRoleChangeOutcome', () => {
	it('applies a successful response that carries a config', () => {
		expect(tauriRoleChangeOutcome({ status: 'success', config: serverConfig })).toEqual({
			kind: 'apply',
			config: serverConfig,
			etag: null,
			notice: '',
		});
	});

	it('reloads when the response is not a success with a config', () => {
		for (const response of [undefined, null, {}, { status: 'error' }, { status: 'success' }]) {
			expect(tauriRoleChangeOutcome(response)).toEqual({ kind: 'reload', notice: '' });
		}
	});

	it('reloads and reports the error when the command was rejected', () => {
		expect(tauriRoleChangeOutcome(undefined, new Error('no such role'))).toEqual({
			kind: 'reload',
			notice: `${ROLE_CHANGE_FAILED}: no such role`,
		});
		expect(tauriRoleChangeOutcome(undefined, 'ipc down').notice).toBe(
			`${ROLE_CHANGE_FAILED}: ipc down`
		);
	});
});
