/**
 * Shared client for the server config plane (`/config*`), issue #3543.
 *
 * Every desktop caller of `GET /config`, `POST /config` and
 * `POST /config/selected_role` goes through this module so the contract lives
 * in one place:
 *
 * - Every read and write returns a {@link ConfigSnapshot}: the config and the
 *   `ETag` the server attached to it. Every write sends `If-Match` (the server
 *   answers 428 without it and 412 when stale).
 * - A whole-document `saveConfig(snapshot)` sends exactly `snapshot.etag`,
 *   the version its body was drafted from, never a newer tag this shared
 *   client saw since. A draft based on an older config therefore gets 412,
 *   not a silent overwrite. A snapshot with no tag is not sent: the client
 *   reads and returns a `conflict` with the fresh config. Only `selectRole`,
 *   whose body names one field, writes against the latest tag it saw (and
 *   reads first when it has none).
 * - On 412 the config is re-read once and the caller gets a `conflict`
 *   result carrying the fresh config and {@link CONFIG_CHANGED_MESSAGE}. The
 *   write is not retried: the user decides whether to apply it again.
 * - `"[REDACTED]"` values from the server are sent back unchanged, which
 *   tells the server to keep the stored secret. Nothing here blanks them.
 * - No `Authorization` header is ever sent. The browser UI talks only to a
 *   server in loopback mode (desktop and dev). A server-wide config key can
 *   never live in the UI: any value built into the bundle is public.
 */
import { CONFIG } from '../config';

/** Marker the server puts in place of every secret value. */
export const REDACTED = '[REDACTED]';

/** Shown when a write was refused because the config changed elsewhere. */
export const CONFIG_CHANGED_MESSAGE =
	'Configuration changed elsewhere, reloaded. Review it and save again.';

/** Shown when a whole config was saved without having been read first. */
export const CONFIG_NOT_LOADED_MESSAGE =
	'Configuration was not loaded before saving, reloaded. Review it and save again.';

/** A config as returned inside `{ status, config }` by the server. */
// biome-ignore lint/suspicious/noExplicitAny: the config is untyped JSON that callers index freely
export type ServerConfig = Record<string, any>;

/** A config read together with the entity tag the server attached to it. */
export interface ConfigSnapshot {
	config: ServerConfig;
	etag: string | null;
}

/** Outcome of a config write. */
export type ConfigWriteResult =
	| { kind: 'saved'; config: ServerConfig; etag: string | null }
	| { kind: 'conflict'; message: string; config: ServerConfig; etag: string | null }
	| { kind: 'error'; status: number; message: string };

/** Error raised by reads, carrying the HTTP status (0 for network errors). */
export class ConfigRequestError extends Error {
	constructor(
		readonly status: number,
		message: string
	) {
		super(message);
		this.name = 'ConfigRequestError';
	}
}

/** Request headers for a config call. `etag` turns the call into a write. */
export function configRequestHeaders(etag?: string | null): Record<string, string> {
	const headers: Record<string, string> = { Accept: 'application/json' };
	if (etag !== undefined) {
		headers['Content-Type'] = 'application/json';
		if (etag) {
			headers['If-Match'] = etag;
		}
	}
	return headers;
}

/**
 * The JSON editor's value (text, or an object already parsed) as a config
 * object. Values, `"[REDACTED]"` included, are kept exactly as written.
 */
export function parseConfigText(value: unknown): ServerConfig {
	const parsed = typeof value === 'string' ? JSON.parse(value) : value;
	if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
		throw new Error('the config must be a JSON object');
	}
	return parsed as ServerConfig;
}

/** Read `{ status, config }` and the `ETag` from a config response. */
export async function readConfigResponse(response: Response): Promise<ConfigSnapshot> {
	const etag = response.headers.get('ETag');
	const body = await response.json();
	if (!body || typeof body !== 'object' || !body.config) {
		throw new ConfigRequestError(response.status, 'config response has no `config` field');
	}
	return { config: body.config, etag };
}

/** The server's error message from a JSON error body, or the status text. */
export async function errorMessage(response: Response): Promise<string> {
	try {
		const body = await response.clone().json();
		if (body && typeof body.message === 'string') {
			return body.message;
		}
	} catch {
		// Not JSON: fall through to the status line.
	}
	return `HTTP ${response.status}${response.statusText ? `: ${response.statusText}` : ''}`;
}

/** Options for {@link ConfigClient}. */
export interface ConfigClientOptions {
	/** Server origin, e.g. `http://localhost:8000` (no trailing slash needed). */
	baseUrl: string;
}

/** Client for the config plane; remembers the last ETag it saw for `selectRole`. */
export class ConfigClient {
	private readonly baseUrl: string;
	private etag: string | null = null;

	constructor(options: ConfigClientOptions) {
		this.baseUrl = options.baseUrl.replace(/\/+$/, '');
	}

	/**
	 * The entity tag of the last config this client read or wrote, if any.
	 * Only `selectRole` writes against it; a whole config is saved against the
	 * tag of its own snapshot.
	 */
	get currentEtag(): string | null {
		return this.etag;
	}

	/**
	 * `GET /config`. Keep the returned snapshot (config and ETag together) with
	 * any draft made from it and pass it to {@link saveConfig}. Throws
	 * {@link ConfigRequestError}.
	 */
	async getConfig(): Promise<ConfigSnapshot> {
		const response = await fetch(`${this.baseUrl}/config`, {
			headers: configRequestHeaders(),
		});
		if (!response.ok) {
			throw new ConfigRequestError(response.status, await errorMessage(response));
		}
		const snapshot = await readConfigResponse(response);
		this.etag = snapshot.etag;
		return snapshot;
	}

	/** `GET /config/schema`. */
	async getSchema(): Promise<unknown> {
		const response = await fetch(`${this.baseUrl}/config/schema`, {
			headers: configRequestHeaders(),
		});
		if (!response.ok) {
			throw new ConfigRequestError(response.status, await errorMessage(response));
		}
		return response.json();
	}

	/**
	 * `POST /config` with the whole config of `snapshot`, sent with exactly
	 * `snapshot.etag`: the version the draft was made from. A config that
	 * changed since, through this client or any other writer, gets a
	 * `conflict` and is not overwritten. A snapshot with no tag may be stale,
	 * so it is not sent: the config is read and returned as a `conflict` with
	 * {@link CONFIG_NOT_LOADED_MESSAGE}. `"[REDACTED]"` values are sent as
	 * they are so the server keeps the stored secrets.
	 */
	async saveConfig(snapshot: ConfigSnapshot): Promise<ConfigWriteResult> {
		if (!snapshot.etag) {
			try {
				const fresh = await this.getConfig();
				return { kind: 'conflict', message: CONFIG_NOT_LOADED_MESSAGE, ...fresh };
			} catch (error) {
				return writeError(error);
			}
		}
		return this.write('/config', snapshot.config, snapshot.etag);
	}

	/**
	 * `POST /config/selected_role`. The body names one field, so with no
	 * snapshot yet the client reads first and writes against that version.
	 */
	async selectRole(roleName: string): Promise<ConfigWriteResult> {
		if (this.etag === null) {
			try {
				await this.getConfig();
			} catch (error) {
				return writeError(error);
			}
		}
		return this.write('/config/selected_role', { selected_role: roleName }, this.etag);
	}

	private async write(
		path: string,
		body: unknown,
		etag: string | null
	): Promise<ConfigWriteResult> {
		try {
			const response = await fetch(`${this.baseUrl}${path}`, {
				method: 'POST',
				headers: configRequestHeaders(etag),
				body: JSON.stringify(body),
			});
			if (response.ok) {
				const snapshot = await readConfigResponse(response);
				this.etag = snapshot.etag;
				return { kind: 'saved', ...snapshot };
			}
			if (response.status === 412) {
				const fresh = await this.getConfig();
				return { kind: 'conflict', message: CONFIG_CHANGED_MESSAGE, ...fresh };
			}
			return { kind: 'error', status: response.status, message: await errorMessage(response) };
		} catch (error) {
			return writeError(error);
		}
	}
}

/** A thrown read or network failure as an `error` write result. */
function writeError(error: unknown): ConfigWriteResult {
	const status = error instanceof ConfigRequestError ? error.status : 0;
	const message = error instanceof Error ? error.message : String(error);
	return { kind: 'error', status, message };
}

let sharedClient: ConfigClient | undefined;

/** The app-wide client for the configured server. */
export function configClient(): ConfigClient {
	sharedClient ??= new ConfigClient({ baseUrl: CONFIG.ServerURL });
	return sharedClient;
}
