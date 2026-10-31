/**
 * State transition for a whole-config edit (JSON editor, fetch tab and
 * wizard), issue #3543.
 *
 * The global `configStore` holds only configs the server confirmed. An editor
 * keeps its draft together with the ETag of the snapshot it was made from and
 * submits both; the store changes only from the server's answer:
 *
 * - saved: the server's config and its new ETag become the state;
 * - conflict (412, or a draft that was never loaded): the server's current
 *   config becomes the state and the notice asks the user to save again;
 * - error: the store keeps the previous confirmed config. The draft is not
 *   applied anywhere, so the user can fix it and retry.
 *
 * In Tauri the `update_config` command answers `{ status, config }`. Only a
 * successful answer carrying a config is applied; a rejected command keeps
 * the previous state, and a success without a config reloads it.
 */
import { invoke } from '@tauri-apps/api/tauri';
import type { ConfigClient, ConfigSnapshot, ConfigWriteResult, ServerConfig } from './configClient';

/** What an editor does after its write finished. */
export type ConfigEditOutcome =
	| { kind: 'apply'; snapshot: ConfigSnapshot; notice: string }
	| { kind: 'keep'; notice: string }
	| { kind: 'reload'; notice: string };

/** An outcome with any `reload` already resolved into `apply` or `keep`. */
export type SettledConfigEdit = Exclude<ConfigEditOutcome, { kind: 'reload' }>;

/** Prefix of the notice shown when a config write failed. */
export const CONFIG_SAVE_FAILED = 'Saving configuration failed';

/** Outcome of `POST /config` made through the config client. */
export function configEditOutcome(result: ConfigWriteResult): SettledConfigEdit {
	switch (result.kind) {
		case 'saved':
			return { kind: 'apply', snapshot: { config: result.config, etag: result.etag }, notice: '' };
		case 'conflict':
			return {
				kind: 'apply',
				snapshot: { config: result.config, etag: result.etag },
				notice: result.message,
			};
		case 'error':
			return { kind: 'keep', notice: `${CONFIG_SAVE_FAILED}: ${result.message}` };
	}
}

/** The config inside a Tauri `{ status: 'success', config }` response, if any. */
function tauriConfig(response: unknown): ServerConfig | undefined {
	const body = response as { status?: unknown; config?: unknown } | null | undefined;
	if (body && body.status === 'success' && body.config && typeof body.config === 'object') {
		return body.config as ServerConfig;
	}
	return undefined;
}

/**
 * Outcome of the Tauri `update_config` command: its response on success, or
 * the error it was rejected with. Tauri configs carry no ETag.
 */
export function tauriConfigEditOutcome(response: unknown, error?: unknown): ConfigEditOutcome {
	if (error !== undefined) {
		const message = error instanceof Error ? error.message : String(error);
		return { kind: 'keep', notice: `${CONFIG_SAVE_FAILED}: ${message}` };
	}
	const config = tauriConfig(response);
	if (config) {
		return { kind: 'apply', snapshot: { config, etag: null }, notice: '' };
	}
	return { kind: 'reload', notice: '' };
}

/**
 * Outcome of re-reading the config after an unconfirmed Tauri write: the
 * `get_config` response, or the error it was rejected with.
 */
export function tauriReloadOutcome(
	pending: ConfigEditOutcome,
	response: unknown,
	error?: unknown
): SettledConfigEdit {
	if (pending.kind !== 'reload') return pending;
	const config = error === undefined ? tauriConfig(response) : undefined;
	if (config) {
		return { kind: 'apply', snapshot: { config, etag: null }, notice: pending.notice };
	}
	return { kind: 'keep', notice: pending.notice };
}

/** Where a config edit goes. */
export interface ConfigEditTarget {
	/** True in the Tauri app, where the `update_config` command is used. */
	tauri: boolean;
	/** The REST client used outside Tauri. */
	client: ConfigClient;
}

/**
 * Submit `draft` (an edited config and the ETag of the snapshot it was made
 * from) and wait for the server's answer. Nothing is applied here: the caller
 * updates its stores from an `apply` outcome only.
 */
export async function submitConfigEdit(
	draft: ConfigSnapshot,
	target: ConfigEditTarget
): Promise<SettledConfigEdit> {
	if (!target.tauri) {
		return configEditOutcome(await target.client.saveConfig(draft));
	}
	let outcome: ConfigEditOutcome;
	try {
		outcome = tauriConfigEditOutcome(await invoke('update_config', { configNew: draft.config }));
	} catch (error) {
		outcome = tauriConfigEditOutcome(undefined, error);
	}
	if (outcome.kind !== 'reload') return outcome;
	try {
		return tauriReloadOutcome(outcome, await invoke('get_config'));
	} catch (error) {
		return tauriReloadOutcome(outcome, undefined, error);
	}
}
