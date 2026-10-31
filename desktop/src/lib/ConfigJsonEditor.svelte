<script lang="ts">
import { get } from 'svelte/store';
// import { JSONEditor } from 'svelte-jsoneditor'; // Removed - using textarea instead
import { configEtag, configStore, is_tauri } from '$lib/stores';
import { configClient, parseConfigText } from './configClient';
import { submitConfigEdit } from './configEdit';

let _content = $state({
	json: $configStore,
});
// ETag of the server snapshot the text above was drafted from.
let draftEtag = $state<string | null>($configEtag);
// Notice shown after a refused or conflicting write.
let configNotice = $state('');

async function _handleChange(updatedContent: any) {
	let next: any;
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
		{ tauri: get(is_tauri), client: configClient() }
	);
	configNotice = outcome.notice;
	if (outcome.kind === 'apply') {
		configEtag.set(outcome.snapshot.etag);
		configStore.set(outcome.snapshot.config as any);
	}
}

$effect(() => {
	// Draft from the current confirmed config and keep the version it came from.
	_content = { json: $configStore };
	draftEtag = $configEtag;
});
</script>

<div class="box">
  <p>
    <i>The best editing experience is to configure Atomic Server, in the meantime use editor below. You will need to refresh page via Command R or Ctrl-R to see changes</i>
  </p>
  {#if configNotice}
    <p class="help is-warning" data-testid="config-notice">{configNotice}</p>
  {/if}
  <div class="editor">
    <textarea class="textarea" rows="20" bind:value={_content.json} on:change={() => _handleChange(_content)} style="font-family: monospace;"></textarea>
  </div>
</div>
