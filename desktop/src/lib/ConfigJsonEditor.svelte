<script lang="ts">
import { invoke } from '@tauri-apps/api/tauri';
import { get } from 'svelte/store';
// import { JSONEditor } from 'svelte-jsoneditor'; // Removed - using textarea instead
import { configStore, is_tauri } from '$lib/stores';
import { configClient, parseConfigText } from './configClient';

let _content = $state({
	json: $configStore,
});
// Notice shown after a refused or conflicting write.
let configNotice = $state('');

async function _handleChange(updatedContent: any) {
	console.log('contents changed:', updatedContent);
	console.log('is tauri', $is_tauri);
	let next: any;
	try {
		next = parseConfigText(updatedContent.json);
	} catch (e) {
		configNotice = `Not valid JSON: ${e instanceof Error ? e.message : String(e)}`;
		return;
	}
	configStore.update((config) => {
		config = next;
		return config;
	});
	if (get(is_tauri)) {
		console.log('Updating config on server');
		invoke('update_config', { configNew: next })
			.then((res) => {
				console.log(`Message: ${res}`);
			})
			.catch((e) => console.error(e));
	} else {
		// "[REDACTED]" values are sent back unchanged so the server keeps them.
		const result = await configClient().saveConfig(next);
		if (result.kind === 'error') {
			configNotice = `Saving configuration failed: ${result.message}`;
			return;
		}
		configNotice = result.kind === 'conflict' ? result.message : '';
		configStore.set(result.config as any);
		_content = { json: result.config as any };
		return;
	}
	_content = updatedContent;
	_content;
}

$effect(() => {
	// Initialize content with current config
	_content = { json: $configStore };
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
