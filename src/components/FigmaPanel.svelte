<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';

  let {
    onSendPrompt,
  }: {
    onSendPrompt: (prompt: string) => void;
  } = $props();

  let figmaUrl = $state('');
  let figmaToken = $state('');
  let isSaved = $state(false);
  let embedUrl = $state<string | null>(null);

  onMount(async () => {
    try {
      const savedToken = await api.getSetting('figma_access_token');
      if (savedToken) {
        figmaToken = savedToken;
        isSaved = true;
      }
      const savedUrl = await api.getSetting('figma_recent_url');
      if (savedUrl) {
        figmaUrl = savedUrl;
        updateEmbed(savedUrl);
      }
    } catch (e) {
      console.error('Failed to load figma settings:', e);
    }
  });

  async function saveToken() {
    if (!figmaToken.trim()) return;
    try {
      await api.setSetting('figma_access_token', figmaToken.trim());
      isSaved = true;
    } catch (e) {
      console.error('Failed to save token:', e);
    }
  }

  function updateEmbed(url: string) {
    if (!url.trim()) {
      embedUrl = null;
      return;
    }
    // Convert https://www.figma.com/design/... or file/... to embed url
    try {
      const cleanUrl = url.trim();
      embedUrl = `https://www.figma.com/embed?embed_host=rednow&url=${encodeURIComponent(cleanUrl)}`;
      api.setSetting('figma_recent_url', cleanUrl).catch(() => {});
    } catch {
      embedUrl = null;
    }
  }

  function handleUrlChange() {
    updateEmbed(figmaUrl);
  }

  function generateCodePrompt() {
    if (!figmaUrl.trim()) return;
    const prompt = `Please inspect the Figma design at ${figmaUrl.trim()} using the Figma MCP server. Extract the component layout, colors, typography, and spacing, and generate pixel-accurate code matching our project design system.`;
    onSendPrompt(prompt);
  }

  function extractTokensPrompt() {
    if (!figmaUrl.trim()) return;
    const prompt = `Extract all design tokens (colors, font sizes, border radii, shadows) from the Figma file at ${figmaUrl.trim()} and output them as CSS variables or Tailwind theme configuration.`;
    onSendPrompt(prompt);
  }
</script>

<div class="figma-panel">
  <div class="panel-header">
    <div class="title-row">
      <span class="figma-logo">🎨</span>
      <span class="title">FIGMA STUDIO</span>
    </div>
  </div>

  <div class="figma-inputs">
    <!-- Token Setup -->
    <div class="form-row">
      <label for="figma-token">Figma Access Token (PAT):</label>
      <div class="input-with-btn">
        <input
          id="figma-token"
          type="password"
          bind:value={figmaToken}
          placeholder="figd_..."
        />
        <button class="btn-save" onclick={saveToken}>
          {isSaved ? '✓ Saved' : 'Save'}
        </button>
      </div>
      <span class="hint">Required for Figma MCP tool to read components and tokens.</span>
    </div>

    <!-- Figma File URL -->
    <div class="form-row">
      <label for="figma-url">Figma File / Node URL:</label>
      <input
        id="figma-url"
        type="text"
        bind:value={figmaUrl}
        onchange={handleUrlChange}
        placeholder="https://www.figma.com/design/KEY/Title?node-id=..."
      />
    </div>

    <!-- Quick Action Prompts -->
    {#if figmaUrl.trim()}
      <div class="agent-actions">
        <button class="btn-action" onclick={generateCodePrompt}>
          ⚡ Implement Figma to Code
        </button>
        <button class="btn-action secondary" onclick={extractTokensPrompt}>
          💎 Extract Design Tokens
        </button>
      </div>
    {/if}
  </div>

  <!-- Live Figma Embed Viewer -->
  <div class="embed-viewport">
    {#if embedUrl}
      <iframe
        src={embedUrl}
        title="Figma Live Preview"
        allowfullscreen
      ></iframe>
    {:else}
      <div class="embed-placeholder">
        <div class="placeholder-icon">🎨</div>
        <h3>Figma Design Canvas</h3>
        <p>Paste a Figma design URL above to preview the frames or ask the agent to turn designs into code.</p>
        <div class="mcp-hint">
          <span>Powered by <code>figma-developer-mcp</code> & <code>figwright</code></span>
        </div>
      </div>
    {/if}
  </div>
</div>

<style>
  .figma-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-surface);
  }

  .panel-header {
    padding: 8px 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .title-row {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    font-weight: 600;
    color: var(--text-faint);
  }

  .figma-inputs {
    padding: 10px 12px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .form-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .form-row label {
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
  }

  .input-with-btn {
    display: flex;
    gap: 6px;
  }

  .input-with-btn input, .form-row input {
    flex: 1;
    padding: 4px 8px;
    font-size: 12px;
  }

  .btn-save {
    padding: 4px 10px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    border-radius: 4px;
    font-size: 11px;
    color: var(--text-main);
  }

  .hint {
    font-size: 10px;
    color: var(--text-faint);
  }

  .agent-actions {
    display: flex;
    gap: 6px;
    margin-top: 4px;
  }

  .btn-action {
    flex: 1;
    padding: 6px 10px;
    background: var(--accent);
    color: white;
    border-radius: 4px;
    font-size: 11.5px;
    font-weight: 500;
  }

  .btn-action.secondary {
    background: var(--bg-panel);
    border: 1px solid var(--border-strong);
    color: var(--text-main);
  }

  .embed-viewport {
    flex: 1;
    background: #090b0e;
    overflow: hidden;
    position: relative;
  }

  .embed-viewport iframe {
    width: 100%;
    height: 100%;
    border: none;
  }

  .embed-placeholder {
    width: 100%;
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: 20px;
    text-align: center;
    color: var(--text-muted);
  }

  .placeholder-icon {
    font-size: 32px;
    margin-bottom: 8px;
  }

  .embed-placeholder h3 {
    font-size: 14px;
    color: var(--text-main);
    margin-bottom: 6px;
  }

  .embed-placeholder p {
    font-size: 12px;
    color: var(--text-muted);
    max-width: 280px;
    margin-bottom: 14px;
    line-height: 1.4;
  }

  .mcp-hint {
    font-size: 10.5px;
    color: var(--text-faint);
  }

  .mcp-hint code {
    background: var(--bg-panel);
    padding: 2px 4px;
    border-radius: 3px;
    color: var(--accent);
  }
</style>
