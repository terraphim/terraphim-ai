/**
 * Pure tests of the whole-config edit state transition (issue #3543).
 * Results from the real server are covered in configClient.test.ts.
 */
import { describe, expect, it } from 'vitest';
import {
	CONFIG_CHANGED_MESSAGE,
	CONFIG_NOT_LOADED_MESSAGE,
	type ConfigWriteResult,
} from './configClient';
import {
	CONFIG_SAVE_FAILED,
	configEditOutcome,
	tauriConfigEditOutcome,
	tauriReloadOutcome,
} from './configEdit';

const serverConfig = { selected_role: 'Reviewer', global_shortcut: 'Ctrl+Shift+S' };

describe('configEditOutcome', () => {
	it('applies the config the server saved with its new ETag', () => {
		const result: ConfigWriteResult = { kind: 'saved', config: serverConfig, etag: '"t1"' };
		expect(configEditOutcome(result)).toEqual({
			kind: 'apply',
			snapshot: { config: serverConfig, etag: '"t1"' },
			notice: '',
		});
	});

	it('on a conflict applies the server config, not the draft, and says why', () => {
		for (const message of [CONFIG_CHANGED_MESSAGE, CONFIG_NOT_LOADED_MESSAGE]) {
			const result: ConfigWriteResult = {
				kind: 'conflict',
				message,
				config: serverConfig,
				etag: '"t2"',
			};
			expect(configEditOutcome(result)).toEqual({
				kind: 'apply',
				snapshot: { config: serverConfig, etag: '"t2"' },
				notice: message,
			});
		}
	});

	it('on any error keeps the previous state and reports why', () => {
		for (const status of [0, 400, 401, 403, 413, 415, 428, 500]) {
			const result: ConfigWriteResult = { kind: 'error', status, message: `failure ${status}` };
			expect(configEditOutcome(result)).toEqual({
				kind: 'keep',
				notice: `${CONFIG_SAVE_FAILED}: failure ${status}`,
			});
		}
	});
});

describe('tauriConfigEditOutcome', () => {
	it('applies a successful response that carries a config, with no ETag', () => {
		expect(tauriConfigEditOutcome({ status: 'success', config: serverConfig })).toEqual({
			kind: 'apply',
			snapshot: { config: serverConfig, etag: null },
			notice: '',
		});
	});

	it('keeps the previous state when the command was rejected', () => {
		expect(tauriConfigEditOutcome(undefined, new Error('invalid config'))).toEqual({
			kind: 'keep',
			notice: `${CONFIG_SAVE_FAILED}: invalid config`,
		});
		expect(tauriConfigEditOutcome(undefined, 'ipc down').notice).toBe(
			`${CONFIG_SAVE_FAILED}: ipc down`
		);
	});

	it('reloads when the response is not a success with a config', () => {
		for (const response of [undefined, null, 'ok', {}, { status: 'error' }, { status: 'success' }]) {
			expect(tauriConfigEditOutcome(response)).toEqual({ kind: 'reload', notice: '' });
		}
	});
});

describe('tauriReloadOutcome', () => {
	const pending = { kind: 'reload', notice: '' } as const;

	it('applies the reloaded config', () => {
		expect(tauriReloadOutcome(pending, { status: 'success', config: serverConfig })).toEqual({
			kind: 'apply',
			snapshot: { config: serverConfig, etag: null },
			notice: '',
		});
	});

	it('keeps the previous state when the reload fails or carries no config', () => {
		expect(tauriReloadOutcome(pending, undefined, new Error('ipc down'))).toEqual({
			kind: 'keep',
			notice: '',
		});
		expect(tauriReloadOutcome(pending, { status: 'error' })).toEqual({ kind: 'keep', notice: '' });
	});

	it('passes a settled outcome through unchanged', () => {
		const keep = { kind: 'keep', notice: 'n' } as const;
		expect(tauriReloadOutcome(keep, { status: 'success', config: serverConfig })).toBe(keep);
	});
});
