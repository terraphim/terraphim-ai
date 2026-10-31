/**
 * Tests for the shared config-plane client (issue #3543).
 *
 * The pure helpers are tested over real `Response` values. The client itself
 * is tested against the real `terraphim_server` binary, started as a child
 * process with its own temporary HOME, settings and SQLite store. Point
 * `TERRAPHIM_SERVER_BIN` at the binary (built with
 * `cargo build -p terraphim_server`); without it the server tests are skipped
 * and the pure tests still run. With `TERRAPHIM_CONFIG_SECURITY_E2E=1` the
 * server tests are required: a missing or wrong `TERRAPHIM_SERVER_BIN` fails
 * them with a clear error instead of skipping.
 */
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
	CONFIG_CHANGED_MESSAGE,
	CONFIG_NOT_LOADED_MESSAGE,
	ConfigClient,
	configRequestHeaders,
	errorMessage,
	parseConfigText,
	REDACTED,
	readConfigResponse,
} from './configClient';
import { CONFIG_SAVE_FAILED, submitConfigEdit } from './configEdit';
import { roleChangeOutcome } from './roleSelection';

const LLM_KEY = 'sk-desktop-test-secret-1111';
const API_KEY = 'desktop-config-key-0123456789';

describe('configRequestHeaders', () => {
	it('never sends Authorization: the browser UI holds no config key', () => {
		expect(configRequestHeaders()).toEqual({ Accept: 'application/json' });
		expect(configRequestHeaders('"abc"')).not.toHaveProperty('Authorization');
	});

	it('marks writes as JSON and sends the ETag as If-Match', () => {
		const headers = configRequestHeaders('"abc"');
		expect(headers['Content-Type']).toBe('application/json');
		expect(headers['If-Match']).toBe('"abc"');
		expect(configRequestHeaders()).not.toHaveProperty('If-Match');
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

/** Set to `1` to make the real-server tests mandatory. */
const REQUIRE_SERVER_ENV = 'TERRAPHIM_CONFIG_SECURITY_E2E';
const serverRequired = process.env[REQUIRE_SERVER_ENV] === '1';

const serverBinary = (() => {
	const explicit = process.env.TERRAPHIM_SERVER_BIN;
	if (explicit) {
		return existsSync(explicit) ? explicit : undefined;
	}
	if (serverRequired) {
		// Required runs use exactly the binary named, never a stale build.
		return undefined;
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

/** Run the server suites when a binary was found or they are required. */
const runServerSuites = Boolean(serverBinary) || serverRequired;

/** The binary to start; throws the reason when a required run has none. */
function requireServerBinary(): string {
	if (serverBinary) {
		return serverBinary;
	}
	const explicit = process.env.TERRAPHIM_SERVER_BIN;
	const reason = explicit
		? `TERRAPHIM_SERVER_BIN points at a missing file: ${explicit}`
		: 'TERRAPHIM_SERVER_BIN is not set';
	throw new Error(
		`${REQUIRE_SERVER_ENV}=1 requires the real terraphim_server binary, but ${reason}. ` +
			'Build it with `cargo build -p terraphim_server` and set TERRAPHIM_SERVER_BIN to its path.'
	);
}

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
	const binary = requireServerBinary();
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
	const child = spawn(binary, ['--config', configPath], {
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

describe.skipIf(!runServerSuites)('ConfigClient against a loopback-mode server', () => {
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

	it('selectRole without a prior read reads first, so If-Match is never missing', async () => {
		const writer = client();
		const result = await writer.selectRole('Engineer');
		expect(result.kind).toBe('saved');
		expect(writer.currentEtag).not.toBeNull();
	});

	it('a stale whole config never overwrites a newer save, whichever client sends it', async () => {
		// Writer A reads; writer B then saves a change.
		const snapshotA = await client().getConfig();
		const writerB = client();
		const snapshotB = await writerB.getConfig();
		snapshotB.config.global_shortcut = 'Ctrl+Shift+B';
		expect((await writerB.saveConfig(snapshotB)).kind).toBe('saved');

		// A's stale body goes out with A's own version, so a fresh client
		// gets 412 and reports a conflict carrying B's config.
		snapshotA.config.global_shortcut = 'Ctrl+Shift+A';
		const result = await client().saveConfig(snapshotA);
		expect(result).toMatchObject({ kind: 'conflict', message: CONFIG_CHANGED_MESSAGE });
		if (result.kind === 'conflict') {
			expect(result.config.global_shortcut).toBe('Ctrl+Shift+B');
		}

		// A body with no version is not sent at all.
		const unversioned = await client().saveConfig({ config: snapshotA.config, etag: null });
		expect(unversioned).toMatchObject({ kind: 'conflict', message: CONFIG_NOT_LOADED_MESSAGE });
		expect((await client().getConfig()).config.global_shortcut).toBe('Ctrl+Shift+B');
	});

	it('sends "[REDACTED]" back unchanged so the server keeps the stored secret', async () => {
		const writer = client();
		const snapshot = await writer.getConfig();
		snapshot.config.global_shortcut = 'Ctrl+Shift+K';
		const saved = await writer.saveConfig(snapshot);
		expect(saved.kind).toBe('saved');
		if (saved.kind !== 'saved') return;
		expect(saved.config.global_shortcut).toBe('Ctrl+Shift+K');
		expect(saved.config.roles.Engineer.llm_api_key).toBe(REDACTED);

		// The marker reaches the server as sent: where nothing is stored the
		// server refuses it (400) instead of storing the literal.
		const next = await writer.getConfig();
		next.config.roles.Reviewer.llm_api_key = REDACTED;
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

	it('role selector state follows only what the server answered', async () => {
		const observer = client();
		const persisted = async () => (await observer.getConfig()).config.selected_role;
		expect(await persisted()).toBe('Engineer');

		// Saved: apply the server's config, which names the new role.
		const selector = client();
		const saved = roleChangeOutcome(await selector.selectRole('Reviewer'));
		expect(saved.kind).toBe('apply');
		if (saved.kind === 'apply') expect(saved.config.selected_role).toBe('Reviewer');

		// Error: a role the server refuses (400) reloads; nothing changed on the server.
		const refused = roleChangeOutcome(await selector.selectRole('No Such Role'));
		expect(refused.kind).toBe('reload');
		expect(refused.notice).toContain('No Such Role');
		expect(await persisted()).toBe('Reviewer');

		// Conflict: another writer moved the role; the selector shows the
		// server's role, not the one it asked for.
		expect((await client().selectRole('Engineer')).kind).toBe('saved');
		const conflict = roleChangeOutcome(await selector.selectRole('Reviewer'));
		expect(conflict).toMatchObject({ kind: 'apply', notice: CONFIG_CHANGED_MESSAGE });
		if (conflict.kind === 'apply') expect(conflict.config.selected_role).toBe('Engineer');
		expect(await persisted()).toBe('Engineer');
	});

	it('an editor snapshot read before a role change through the same client gets 412', async () => {
		// One shared client, as in the app: the editor reads A at E1.
		const shared = client();
		const editorDraft = await shared.getConfig();
		expect(editorDraft.config.selected_role).toBe('Engineer');

		// The role selector writes through the same client, moving it to E2.
		const roleWrite = await shared.selectRole('Reviewer');
		expect(roleWrite.kind).toBe('saved');
		expect(shared.currentEtag).not.toBe(editorDraft.etag);

		// The editor submits stale A with its own snapshot: it goes out with
		// E1, not the client's E2, so the server refuses it.
		editorDraft.config.global_shortcut = 'Ctrl+Shift+E';
		const result = await shared.saveConfig(editorDraft);
		expect(result).toMatchObject({ kind: 'conflict', message: CONFIG_CHANGED_MESSAGE });
		if (result.kind === 'conflict') expect(result.config.selected_role).toBe('Reviewer');

		const persisted = (await client().getConfig()).config;
		expect(persisted.selected_role).toBe('Reviewer');
		expect(persisted.global_shortcut).not.toBe('Ctrl+Shift+E');
	});

	it('an editor applies only what the server confirmed', async () => {
		const target = { tauri: false, client: client() };
		const before = await client().getConfig();

		// Error: a "[REDACTED]" marker with nothing stored is refused (400).
		// The outcome keeps the previous state and the server is unchanged.
		const bad = structuredClone(before);
		bad.config.global_shortcut = 'Ctrl+Shift+X';
		bad.config.roles.Reviewer.llm_api_key = REDACTED;
		const refused = await submitConfigEdit(bad, target);
		expect(refused.kind).toBe('keep');
		expect(refused.notice).toContain(CONFIG_SAVE_FAILED);
		expect((await client().getConfig()).config.global_shortcut).toBe(
			before.config.global_shortcut
		);

		// Saved: apply the server's config and its new version.
		const good = structuredClone(before);
		good.config.global_shortcut = 'Ctrl+Shift+S';
		const saved = await submitConfigEdit(good, target);
		expect(saved).toMatchObject({ kind: 'apply', notice: '' });
		if (saved.kind !== 'apply') return;
		expect(saved.snapshot.config.global_shortcut).toBe('Ctrl+Shift+S');
		expect(saved.snapshot.etag).not.toBe(before.etag);

		// Conflict: the old draft again is refused (412); apply the server's
		// current config, not the draft.
		const stale = structuredClone(before);
		stale.config.global_shortcut = 'Ctrl+Shift+T';
		const conflict = await submitConfigEdit(stale, target);
		expect(conflict).toMatchObject({ kind: 'apply', notice: CONFIG_CHANGED_MESSAGE });
		if (conflict.kind === 'apply') {
			expect(conflict.snapshot.config.global_shortcut).toBe('Ctrl+Shift+S');
			expect(conflict.snapshot.etag).toBe(saved.snapshot.etag);
		}
	});
});

describe.skipIf(!runServerSuites)('ConfigClient against a server with a config key', () => {
	let server: RunningServer | undefined;

	beforeAll(async () => {
		server = await startServer({ TERRAPHIM_SERVER_API_KEY: API_KEY });
	}, 90_000);
	afterAll(() => stopServer(server));

	it('sends no key, so a keyed server refuses it and nothing changes', async () => {
		const baseUrl = (server as RunningServer).baseUrl;
		const ui = new ConfigClient({ baseUrl });
		await expect(ui.getConfig()).rejects.toMatchObject({ status: 401 });
		expect(await ui.selectRole('Reviewer')).toMatchObject({ kind: 'error', status: 401 });
		const stale = { config: { selected_role: 'Reviewer' }, etag: '"stale"' };
		expect(await ui.saveConfig(stale)).toMatchObject({
			kind: 'error',
			status: 401,
		});

		// The key is for scripts and services; with it the role is unchanged.
		const persisted = await fetch(`${baseUrl}/config`, {
			headers: { Authorization: `Bearer ${API_KEY}` },
		});
		expect(persisted.status).toBe(200);
		expect((await persisted.json()).config.selected_role).toBe('Engineer');
	});
});
