<script lang="ts">
// @ts-nocheck
import { Agent } from '@tomic/lib';
import { store } from '@tomic/svelte';
import { Button, Field, Input, Select, Switch } from 'svelma';
// import { JSONEditor } from 'svelte-jsoneditor'; // Removed - using textarea instead
import { Route } from 'tinro';
import { configEtag, configStore, is_tauri } from '$lib/stores';
import { configClient, parseConfigText } from '../configClient';
import { submitConfigEdit } from '../configEdit';
import FetchRole from './FetchRole.svelte';

let _content = $state({
	json: $configStore,
});
// ETag of the server snapshot the text above was drafted from.
let draftEtag = $state<string | null>($configEtag);
// Notice shown after a refused or conflicting write.
let configNotice = $state('');
async function _handleChange(updatedContent) {
	let next: Record<string, any>;
	try {
		next = parseConfigText(updatedContent.json);
	} catch (e) {
		configNotice = `Not valid JSON: ${e instanceof Error ? e.message : String(e)}`;
		return;
	}
	// "[REDACTED]" values are sent back unchanged so the server keeps them.
	// The store changes only from the server's answer; on an error it keeps
	// the last confirmed config and the draft stays in the editor.
	const outcome = await submitConfigEdit(
		{ config: next, etag: draftEtag },
		{ tauri: $is_tauri, client: configClient() }
	);
	configNotice = outcome.notice;
	if (outcome.kind === 'apply') {
		configEtag.set(outcome.snapshot.etag);
		configStore.set(outcome.snapshot.config);
		_content = { json: outcome.snapshot.config };
		draftEtag = outcome.snapshot.etag;
	}
}
let isWiki = $state(false);
let fetchUrl = $state(
	'https://raw.githubusercontent.com/terraphim/terraphim-cloud-fastapi/main/data/ref_arch.json'
);
let postUrl = $state('http://localhost:8000/documents/');
let atomicServerUrl = $state('http://localhost:9883/');
let agentSecret = $state<string | undefined>();
const _setAtomicServer = async () => {
	console.log('Updating atomic server configuration');
	const agent = Agent.fromSecret(agentSecret);
	store.setServerUrl(atomicServerUrl);
	console.log('Server set.Setting agent');
	// Type assertion needed due to different @tomic/lib versions between dependencies
	store.setAgent(agent as any);
};

const _handleClickUrl = async () => {
	loadWorker();
};

// import fetchStore from './fetch.js';
// const [data, loading, error, get] = fetchStore(url)
import type {
	PostMessage,
	PostMessageDataRequest,
	PostMessageDataResponse,
} from '$workers/postmessage.ts';

const onWorkerMessage = ({
	data: { msg, data },
}: MessageEvent<PostMessage<PostMessageDataResponse>>) => {
	console.log(msg, data);
};

let syncWorker = $state<Worker | undefined>();

const loadWorker = async () => {
	const SyncWorker = await import('$workers/fetcher.worker?worker');
	syncWorker = new SyncWorker.default();

	syncWorker.onmessage = onWorkerMessage;

	const message: PostMessage<PostMessageDataRequest> = {
		msg: 'fetcher',
		data: {
			url: fetchUrl,
			postUrl: postUrl,
			isWiki: isWiki,
		},
	};
	syncWorker.postMessage(message);
};

import { urls } from '@tomic/lib';
// This functiolity related to atomic server
import { getResource, getValue } from '@tomic/svelte';

// const resource = $store.getResourceLoading('http://localhost:9883/config/y3zx5wtm0bq');
const resource1 = getResource('http://localhost:9883/config/y3zx5wtm0bq');

const _name = getValue<string>(resource1, urls.properties.name);
const _roles = getValue<string[]>(resource1, 'http://localhost:9883/property/role');
// FIXME: update roles to configStore
$effect(() => {
	console.log('Print name', $_name);
	console.log('Print roles', $_roles);
});
</script>

<div class="box">
  <!-- <Tab label="Atomic"> -->
  <Route path="/atomic">
    <Field>
      <Input bind:value={atomicServerUrl} />
    </Field>
    <Field grouped>
      <Input
        type="password"
        placeholder="secret"
        icon="fas fa-lock"
        expanded
        bind:value={agentSecret}
      />
    </Field>
    <Field grouped>
      <Button
        type="is-success"
        class="is-right"
        iconPack="fa"
        iconLeft="check"
        on:click={_setAtomicServer}
        on:submit={_setAtomicServer}>Save</Button
      >
    </Field>
  </Route>
  <!-- <Tab label="JSON"> -->
  <Route path="/json">
    <Field grouped>
      <Input
        type="search"
        placeholder="Fetch JSON"
        icon="search"
        bind:value={fetchUrl}
      />
    </Field>
    <Field grouped>
      <Input
        type="search"
        placeholder="Post JSON"
        icon="search"
        bind:value={postUrl}
      />
      <Switch bind:checked={isWiki}>WikiPage</Switch>
    </Field>
    <Field grouped>
      <Button
        type="is-primary"
        on:click={_handleClickUrl}
        on:submit={_handleClickUrl}>Fetch</Button
      >
    </Field>
  </Route>
  <Route path="/editor">
    <p>
      <i
        >The best editing experience is to configure Atomic Server, in the
        meantime use editor below. You will need to refresh page via Command R
        or Ctrl-R to see changes</i
      >
    </p>
    {#if configNotice}
      <p class="help is-warning" data-testid="config-notice">{configNotice}</p>
    {/if}
    <div class="editor">
      <textarea class="textarea" rows="20" bind:value={_content.json} on:change={() => _handleChange(_content)} style="font-family: monospace;"></textarea>
    </div>
  </Route>
</div>
<hr />
<Field grouped position="is-right">
  <Select>
    {#each $_roles ?? [] as role_value}
      <FetchRole subject={role_value} />
    {/each}
  </Select>
</Field>
<nav class="navbar">
  <div class="navbar-brand">
    <a class="navbar-item" href="/">
      <!-- FIXME: replace home icon with terraphim -->
      <span class="icon" style="color: #333;">
        <i class="fas fa-home"> </i>
      </span>
    </a>
    <a class="navbar-item" href="/fetch/json">Fetch JSON Data</a>
    <a class="navbar-item" href="/fetch/atomic">Set Atomic Server</a>
    <a class="navbar-item" href="/fetch/editor">Edit JSON config</a>
  </div>
</nav>
