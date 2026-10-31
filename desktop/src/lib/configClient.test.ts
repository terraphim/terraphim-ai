/**
 * Tests for the shared config-plane client (issue #3543).
 *
 * The pure helpers are tested over real `Response` values. The client itself
 * is tested against the real `terraphim_server` binary, started as a child
 * process with its own temporary HOME, settings and SQLite store. Point
 * `TERRAPHIM_SERVER_BIN` at the binary (built with
 * `cargo build -p terraphim_server`); without it the server tests are skipped
 * and the pure tests still run.
 */
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
	CONFIG_CHANGED_MESSAGE,
	ConfigClient,
	configRequestHeaders,
	errorMessage,
	parseConfigText,
	REDACTED,
	readConfigResponse,
} from './configClient';

const LLM_KEY = 'sk-desktop-test-secret-1111';
const API_KEY = 'desktop-config-key-0123456789';

describe('configRequestHeaders', () => {
	it('sends no Authorization without a key and a bearer with one', () => {
		expect(configRequestHeaders(undefined)).toEqual({ Accept: 'application/json' });
		expect(configRequestHeaders('  ')).not.toHaveProperty('Authorization');
		expect(configRequestHeaders('k1')).toMatchObject({ Authorization: 'Bearer k1' });
	});

	it('marks writes as JSON and sends the ETag as If-Match', () => {
		const headers = configRequestHeaders(undefined, '"abc"');
		expect(headers['Content-Type']).toBe('application/json');
		expect(headers['If-Match']).toBe('"abc"');
		expect(configRequestHeaders(undefined)).not.toHaveProperty('If-Match');
	});
});

describe('readConfigResponse and errorMessage', () => {
	it('returns the config and its ETag', async () => {
		const response = new Response(
			JSON.stringify({ status: 'success', config: { llm_api_key: REDACTED } }),
			{ headers: { ETag: '"tag-1"', 'Content-Type': 'application/json' } }
		);
		const snapshot = await readConfigResponse(response);
		expect(snapshot.etag).toBe('"tag-1"');
		expect(snapshot.config.llm_api_key).toBe(REDACTED);
	});

	it('prefers the server message and falls back to the status line', async () => {
		const json = new Response(JSON.stringify({ status: 'error', message: 'stale' }), {
			status: 412,
		});
		expect(await errorMessage(json)).toBe('stale');
		const text = new Response('nope', { status: 415, statusText: 'Unsupported Media Type' });
		expect(await errorMessage(text)).toBe('HTTP 415: Unsupported Media Type');
	});
});

describe('parseConfigText', () => {
	it('keeps "[REDACTED]" values exactly as written', () => {
		const text = JSON.stringify({ roles: { Eng: { llm_api_key: REDACTED, name: 'Eng' } } });
		expect(parseConfigText(text).roles.Eng.llm_api_key).toBe(REDACTED);
		const object = { atomic_server_secret: REDACTED };
		expect(parseConfigText(object)).toBe(object);
	});

	it('rejects text that is not a JSON object', () => {
		expect(() => parseConfigText('[1]')).toThrow();
		expect(() => parseConfigText('{')).toThrow();
	});
});

// Real-server tests ---------------------------------------------------------

const serverBinary = (() => {
	const explicit = process.env.TERRAPHIM_SERVER_BIN;
	if (explicit) {
		return existsSync(explicit) ? explicit : undefined;
	}
	const roots = [process.env.CARGO_TARGET_DIR, resolve(__dirname, '../../../target')];
	for (const root of roots) {
		for (const profile of ['debug', 'release']) {
			const candidate = root && join(root, profile, 'terraphim_server');
			if (candidate && existsSync(candidate)) {
				return candidate;
			}
		}
	}
	return undefined;
})();

interface RunningServer {
	baseUrl: string;
	process: ChildProcess;
	dir: string;
	log: () => string;
}

function freePort(): Promise<number> {
	return new Promise((done, fail) => {
		const probe = createServer();
		probe.once('error', fail);
		probe.listen(0, '127.0.0.1', () => {
			const address = probe.address();
			const port = typeof address === 'object' && address ? address.port : 0;
			probe.close(() => done(port));
		});
	});
}

function testConfig(haystack: string) {
	return {
		id: 'Server',
		global_shortcut: 'Ctrl+Shift+T',
		roles: {
			Engineer: {
				shortname: 'eng',
				name: 'Engineer',
				relevance_function: 'title-scorer',
				terraphim_it: false,
				theme: 'spacelab',
				kg: null,
				llm_enabled: false,
				llm_api_key: LLM_KEY,
				haystacks: [
					{ location: haystack, service: 'Ripgrep', read_only: true, extra_parameters: {} },
				],
				extra: {},
			},
			Reviewer: {
				shortname: 'rev',
				name: 'Reviewer',
				relevance_function: 'title-scorer',
				terraphim_it: false,
				theme: 'lumen',
				kg: null,
				haystacks: [],
				extra: {},
			},
		},
		default_role: 'Engineer',
		selected_role: 'Engineer',
	};
}

async function startServer(env: Record<string, string>): Promise<RunningServer> {
	const dir = mkdtempSync(join(tmpdir(), 'terraphim-desktop-config-'));
	const home = join(dir, 'home');
	const settingsDir = join(dir, 'xdg-config', 'terraphim');
	const data = join(dir, 'data');
	const haystack = join(dir, 'haystack');
	for (const path of [home, settingsDir, data, haystack]) {
		mkdirSync(path, { recursive: true });
	}
	const port = await freePort();
	const bind = `127.0.0.1:${port}`;
	writeFileSync(
		join(settingsDir, 'settings.toml'),
		[
			`server_hostname = "${bind}"`,
			`api_endpoint = "http://${bind}/api"`,
			'initialized = true',
			`default_data_path = "${data}"`,
			'',
			'[profiles.sqlite]',
			'type = "sqlite"',
			`datadir = "${data}"`,
			`connection_string = "${join(data, 'terraphim.db')}"`,
			'table = "terraphim_kv"',
			'',
		].join('\n')
	);
	const configPath = join(dir, 'config.json');
	writeFileSync(configPath, JSON.stringify(testConfig(haystack)));

	let output = '';
	const child = spawn(serverBinary as string, ['--config', configPath], {
		cwd: dir,
		env: {
			PATH: process.env.PATH ?? '',
			HOME: home,
			XDG_CONFIG_HOME: join(dir, 'xdg-config'),
			XDG_DATA_HOME: join(dir, 'xdg-data'),
			XDG_CACHE_HOME: join(dir, 'xdg-cache'),
			TERRAPHIM_SETTINGS_PATH: settingsDir,
			RUST_LOG: 'warn',
			...env,
		},
		stdio: ['ignore', 'ignore', 'pipe'],
	});
	child.stderr?.on('data', (chunk) => {
		output += chunk.toString();
	});

	const baseUrl = `http://${bind}`;
	for (let attempt = 0; attempt < 240; attempt += 1) {
		if (child.exitCode !== null) {
			throw new Error(`terraphim_server exited early (${child.exitCode}):\n${output}`);
		}
		try {
			const health = await fetch(`${baseUrl}/health`);
			if (health.ok) {
				return { baseUrl, process: child, dir, log: () => output };
			}
		} catch {
			// Not listening yet.
		}
		await new Promise((done) => setTimeout(done, 250));
	}
	child.kill();
	throw new Error(`terraphim_server not ready:\n${output}`);
}

function stopServer(server: RunningServer | undefined) {
	if (!server) return;
	server.process.kill();
	rmSync(server.dir, { recursive: true, force: true });
}

describe.skipIf(!serverBinary)('ConfigClient against a loopback-mode server', () => {
	let server: RunningServer | undefined;

	beforeAll(async () => {
		server = await startServer({ TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK: '1' });
	}, 90_000);
	afterAll(() => stopServer(server));

	const client = () => new ConfigClient({ baseUrl: (server as RunningServer).baseUrl });

	it('keeps the ETag from GET /config and sees secrets only as "[REDACTED]"', async () => {
		const reader = client();
		expect(reader.currentEtag).toBeNull();
		const { config, etag } = await reader.getConfig();
		expect(etag).toMatch(/^"[0-9a-f]{64}"$/);
		expect(reader.currentEtag).toBe(etag);
		expect(config.roles.Engineer.llm_api_key).toBe(REDACTED);
		expect(JSON.stringify(config)).not.toContain(LLM_KEY);
	});

	it('writes without a prior read by reading first, so If-Match is never missing', async () => {
		const writer = client();
		const result = await writer.selectRole('Engineer');
		expect(result.kind).toBe('saved');
		expect(writer.currentEtag).not.toBeNull();
	});

	it('sends "[REDACTED]" back unchanged so the server keeps the stored secret', async () => {
		const writer = client();
		const { config } = await writer.getConfig();
		config.global_shortcut = 'Ctrl+Shift+K';
		const saved = await writer.saveConfig(config);
		expect(saved.kind).toBe('saved');
		if (saved.kind !== 'saved') return;
		expect(saved.config.global_shortcut).toBe('Ctrl+Shift+K');
		expect(saved.config.roles.Engineer.llm_api_key).toBe(REDACTED);

		// The marker reaches the server as sent: where nothing is stored the
		// server refuses it (400) instead of storing the literal.
		const { config: next } = await writer.getConfig();
		next.roles.Reviewer.llm_api_key = REDACTED;
		const refused = await writer.saveConfig(next);
		expect(refused).toMatchObject({ kind: 'error', status: 400 });
		if (refused.kind === 'error') {
			expect(refused.message).toContain('roles.Reviewer.llm_api_key');
		}
	});

	it('on 412 reloads once, reports the change and does not retry the write', async () => {
		const stale = client();
		await stale.getConfig();
		const staleEtag = stale.currentEtag;

		const other = client();
		const otherWrite = await other.selectRole('Reviewer');
		expect(otherWrite.kind).toBe('saved');

		const conflict = await stale.selectRole('Engineer');
		expect(conflict.kind).toBe('conflict');
		if (conflict.kind !== 'conflict') return;
		expect(conflict.message).toBe(CONFIG_CHANGED_MESSAGE);
		expect(conflict.config.selected_role).toBe('Reviewer');
		expect(stale.currentEtag).not.toBe(staleEtag);
		expect(stale.currentEtag).toBe(other.currentEtag);

		// The refused write was not retried behind the user's back.
		const observer = client();
		expect((await observer.getConfig()).config.selected_role).toBe('Reviewer');

		// A deliberate second attempt uses the reloaded ETag and succeeds.
		const retried = await stale.selectRole('Engineer');
		expect(retried.kind).toBe('saved');
		expect((await observer.getConfig()).config.selected_role).toBe('Engineer');
	});
});

describe.skipIf(!serverBinary)('ConfigClient against a server with a config key', () => {
	let server: RunningServer | undefined;

	beforeAll(async () => {
		server = await startServer({ TERRAPHIM_SERVER_API_KEY: API_KEY });
	}, 90_000);
	afterAll(() => stopServer(server));

	it('sends the configured key as a bearer token and works without one only in loopback mode', async () => {
		const baseUrl = (server as RunningServer).baseUrl;
		const anonymous = new ConfigClient({ baseUrl });
		await expect(anonymous.getConfig()).rejects.toMatchObject({ status: 401 });
		expect(await anonymous.selectRole('Reviewer')).toMatchObject({ kind: 'error', status: 401 });

		const keyed = new ConfigClient({ baseUrl, apiKey: API_KEY });
		expect((await keyed.selectRole('Reviewer')).kind).toBe('saved');
		expect((await keyed.getConfig()).config.selected_role).toBe('Reviewer');
	});
});
