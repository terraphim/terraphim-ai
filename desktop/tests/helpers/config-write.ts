/**
 * Config writes for e2e tests and scripts that talk to terraphim_server
 * directly instead of through `src/lib/configClient.ts`.
 *
 * Since #3543 `POST /config` and `POST /config/selected_role` need the
 * current `ETag` from `GET /config` as `If-Match` (428 without it, 412 when
 * stale). This helper reads the tag, then writes with it. It sends
 * `Authorization: Bearer` when `TERRAPHIM_SERVER_API_KEY` is set.
 */

function authHeaders(): Record<string, string> {
	const key = process.env.TERRAPHIM_SERVER_API_KEY;
	return key ? { Authorization: `Bearer ${key}` } : {};
}

/** `GET /config` and return its `ETag`; throws on an HTTP error. */
export async function readConfigEtag(serverUrl: string): Promise<string> {
	const response = await fetch(`${serverUrl}/config`, { headers: authHeaders() });
	if (!response.ok) {
		throw new Error(`GET /config failed: ${response.status} ${await response.text()}`);
	}
	const etag = response.headers.get('etag');
	if (!etag) {
		throw new Error('GET /config returned no ETag');
	}
	return etag;
}

/**
 * Write `body` (a JSON string or a value to serialise) to `path` with the
 * current `If-Match`. Returns the response so callers keep their own checks.
 */
export async function postConfigWithIfMatch(
	serverUrl: string,
	body: string | unknown,
	path: '/config' | '/config/selected_role' = '/config',
	signal?: AbortSignal
): Promise<Response> {
	const etag = await readConfigEtag(serverUrl);
	return fetch(`${serverUrl}${path}`, {
		method: 'POST',
		signal,
		headers: {
			'Content-Type': 'application/json',
			'If-Match': etag,
			...authHeaders(),
		},
		body: typeof body === 'string' ? body : JSON.stringify(body),
	});
}
