/**
 * Shared client for the server config plane (`/config*`), issue #3543.
 *
 * Every desktop caller of `GET /config`, `POST /config` and
 * `POST /config/selected_role` goes through this module so the contract lives
 * in one place:
 *
 * - The `ETag` from the last config response is kept and sent as `If-Match`
 *   on every write (the server answers 428 without it and 412 when stale).
 * - On 412 the config is re-read once and the caller gets a `conflict`
 *   result carrying the fresh config and {@link CONFIG_CHANGED_MESSAGE}. The
 *   write is not retried: the user decides whether to apply it again.
 * - `"[REDACTED]"` values from the server are sent back unchanged, which
 *   tells the server to keep the stored secret. Nothing here blanks them.
 * - `Authorization: Bearer <key>` is sent only when a key is configured
 *   (`VITE_TERRAPHIM_SERVER_API_KEY`). Desktop and dev servers run in
 *   loopback mode and need no key.
 */
import { CONFIG } from '../config';

/** Marker the server puts in place of every secret value. */
export const REDACTED = '[REDACTED]';

/** Shown when a write was refused because the config changed elsewhere. */
export const CONFIG_CHANGED_MESSAGE =
	'Configuration changed elsewhere, reloaded. Review it and save again.';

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
export function configRequestHeaders(
	apiKey: string | undefined,
	etag?: string | null
): Record<string, string> {
	const headers: Record<string, string> = { Accept: 'application/json' };
	const key = apiKey?.trim();
	if (key) {
		headers.Authorization = `Bearer ${key}`;
	}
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
	/** Optional config-plane key, sent as a bearer token when non-empty. */
	apiKey?: string;
}

/** Stateful client: remembers the last ETag it saw. */
export class ConfigClient {
	private readonly baseUrl: string;
	private readonly apiKey: string | undefined;
	private etag: string | null = null;

	constructor(options: ConfigClientOptions) {
		this.baseUrl = options.baseUrl.replace(/\/+$/, '');
		this.apiKey = options.apiKey;
	}

	/** The entity tag of the last config read or written, if any. */
	get currentEtag(): string | null {
		return this.etag;
	}

	/** `GET /config`, remembering its ETag. Throws {@link ConfigRequestError}. */
	async getConfig(): Promise<ConfigSnapshot> {
		const response = await fetch(`${this.baseUrl}/config`, {
			headers: configRequestHeaders(this.apiKey),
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
			headers: configRequestHeaders(this.apiKey),
		});
		if (!response.ok) {
			throw new ConfigRequestError(response.status, await errorMessage(response));
		}
		return response.json();
	}

	/**
	 * `POST /config` with the whole config. `"[REDACTED]"` values are sent
	 * as they are so the server keeps the stored secrets.
	 */
	saveConfig(config: ServerConfig): Promise<ConfigWriteResult> {
		return this.write('/config', config);
	}

	/** `POST /config/selected_role`. */
	selectRole(roleName: string): Promise<ConfigWriteResult> {
		return this.write('/config/selected_role', { selected_role: roleName });
	}

	private async write(path: string, body: unknown): Promise<ConfigWriteResult> {
		try {
			if (this.etag === null) {
				// Never written blind: read first so If-Match names a version.
				await this.getConfig();
			}
			const response = await fetch(`${this.baseUrl}${path}`, {
				method: 'POST',
				headers: configRequestHeaders(this.apiKey, this.etag),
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
			const status = error instanceof ConfigRequestError ? error.status : 0;
			const message = error instanceof Error ? error.message : String(error);
			return { kind: 'error', status, message };
		}
	}
}

let sharedClient: ConfigClient | undefined;

/** The app-wide client for the configured server. */
export function configClient(): ConfigClient {
	sharedClient ??= new ConfigClient({
		baseUrl: CONFIG.ServerURL,
		apiKey: CONFIG.ServerApiKey,
	});
	return sharedClient;
}
