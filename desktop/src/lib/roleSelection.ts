/**
 * State transition for a role change in the selector (issue #3543).
 *
 * The selector never changes the stores on its own: it asks the server, then
 * shows whatever the server answered. A saved write and a 412 conflict both
 * carry the server's config and its ETag, which become the new state; any error means the
 * stores are reloaded from the persisted config, so the selector shows the
 * role the server really has.
 */
import type { ConfigWriteResult, ServerConfig } from './configClient';

/** What the component does after a role-change request finished. */
export type RoleChangeOutcome =
	| { kind: 'apply'; config: ServerConfig; etag: string | null; notice: string }
	| { kind: 'reload'; notice: string };

/** Prefix of the notice shown when a role change failed. */
export const ROLE_CHANGE_FAILED = 'Changing role failed';

/** Outcome of `POST /config/selected_role` made through the config client. */
export function roleChangeOutcome(result: ConfigWriteResult): RoleChangeOutcome {
	switch (result.kind) {
		case 'saved':
			return { kind: 'apply', config: result.config, etag: result.etag, notice: '' };
		case 'conflict':
			return { kind: 'apply', config: result.config, etag: result.etag, notice: result.message };
		case 'error':
			return { kind: 'reload', notice: `${ROLE_CHANGE_FAILED}: ${result.message}` };
	}
}

/**
 * Outcome of the Tauri `select_role` command: its `{ status, config }`
 * response on success, or the error it was rejected with. Anything that is
 * not a successful response carrying a config reloads.
 */
export function tauriRoleChangeOutcome(response: unknown, error?: unknown): RoleChangeOutcome {
	if (error !== undefined) {
		const message = error instanceof Error ? error.message : String(error);
		return { kind: 'reload', notice: `${ROLE_CHANGE_FAILED}: ${message}` };
	}
	const body = response as { status?: unknown; config?: unknown } | null | undefined;
	if (body && body.status === 'success' && body.config && typeof body.config === 'object') {
		return { kind: 'apply', config: body.config as ServerConfig, etag: null, notice: '' };
	}
	return { kind: 'reload', notice: '' };
}
