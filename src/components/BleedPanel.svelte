<script lang="ts">
  import { onMount } from 'svelte';
  import { bleedRequest, type Design, type Reply, type Scratch, type ScratchDraft } from '../lib/bleed';

  let { draft = $bindable(null) }: { draft?: ScratchDraft | null } = $props();
  let design = $state<Design | null>(null);
  let scratch = $state<Scratch | null>(null);
  let proposal = $state<Extract<Reply, { kind: 'edit' | 'import' }> | null>(null);
  let fill = $state('#e78536');
  let busy = $state<Parameters<typeof bleedRequest>[0]['op'] | null>(null);
  let error = $state('');
  let notice = $state('');
  let mounted = false;
  let dirty = $derived(draft !== null && draft.text !== draft.baseline.text);
  let cancellable = $derived(busy === 'inspect' || busy === 'reopen' || busy === 'apply_edit');

  function receiveScratch(next: Scratch, saved = false) {
    if (!dirty || saved) draft = { text: next.text, baseline: next };
    scratch = next;
  }

  async function run(request: Parameters<typeof bleedRequest>[0]) {
    if (busy) return;
    busy = request.op;
    error = '';
    notice = '';
    proposal = null;
    try {
      const reply = await bleedRequest(request);
      if (!mounted) return;
      switch (reply.kind) {
        case 'snapshot':
          design = reply.data.design;
          receiveScratch(reply.data.scratch);
          break;
        case 'scratch':
          receiveScratch(reply.data, true);
          notice = request.op === 'apply_import' ? 'Imported into IDE scratch.' : 'Scratch saved.';
          break;
        case 'edit':
        case 'import':
          proposal = reply;
          break;
      }
    } catch (cause) {
      error = String(cause);
    } finally {
      busy = null;
    }
  }

  async function cancel() {
    try { await bleedRequest({ op: 'cancel' }); }
    catch (cause) { error = String(cause); }
  }

  onMount(() => {
    mounted = true;
    void run({ op: 'snapshot' });
    return () => { mounted = false; };
  });
</script>

<section class="bleed-panel" aria-label="Bleed">
  <header>
    <h2>Bleed</h2>
    <span class="badge">Synthetic</span>
  </header>

  {#if design}
    {@const revision = design.revision}
    <h3>Synthetic card</h3>
    <div class="metadata"><code>{design.fill}</code><span>Revision {revision}</span></div>
    {#if design.inspection}
      <img src={design.inspection.png} alt="Bleed CPU render of the synthetic card" width="128" height="80" />
      <div class="actions">
        <label>Fill <input type="color" bind:value={fill} disabled={!!busy} onchange={() => (proposal = null)} /></label>
        <button disabled={!!busy || fill.toUpperCase() === design.fill} onclick={() => run({ op: 'prepare_edit', revision, fill })}>Preview edit</button>
      </div>
      <div class="actions">
        <button disabled={!!busy || dirty} onclick={() => run({ op: 'review_import', revision })}>Review import</button>
        {#if design.can_undo}
          <button disabled={!!busy} onclick={() => run({ op: 'undo', revision })}>Undo design edit</button>
        {/if}
      </div>
    {:else}
      <div class="actions">
        <button disabled={!!busy} onclick={() => run({ op: 'reopen', revision })}>Reopen edit</button>
        {#if design.can_undo}
          <button disabled={!!busy} onclick={() => run({ op: 'undo', revision })}>Undo design edit</button>
        {/if}
      </div>
    {/if}
  {:else}
    <button disabled={!!busy} onclick={() => run({ op: 'inspect' })}>Inspect synthetic card</button>
  {/if}

  {#if proposal?.kind === 'edit'}
    {@const { review, before, after } = proposal.data}
    <div class="review">
      <h3>Fill change</h3>
      <div class="actions">
        <span class="swatch" style:background={before}></span><code>{before}</code>
        <span aria-hidden="true">&rarr;</span>
        <span class="swatch" style:background={after}></span><code>{after}</code>
      </div>
      <button onclick={() => run({ op: 'apply_edit', review })}>Approve edit</button>
    </div>
  {:else if proposal?.kind === 'import'}
    {@const { review, before, after } = proposal.data}
    <div class="review">
      <h3>Import to bleed-card.svg</h3>
      <span class="metadata">Before &middot; scratch revision {before.base.revision}</span>
      <pre class="before">{before.text}</pre>
      <span class="metadata">After</span>
      <pre class="after">{after}</pre>
      <button disabled={dirty} onclick={() => run({ op: 'apply_import', review })}>Approve import</button>
    </div>
  {/if}

  {#if cancellable}
    <button onclick={cancel}>Cancel operation</button>
  {/if}
  {#if busy}
    <p role="status">Working...</p>
  {:else if notice}
    <p role="status">{notice}</p>
  {/if}
  {#if error}
    <p role="alert">{error}</p>
  {/if}

  {#if draft}
    {@const current = draft}
    <div class="scratch">
      <h3>IDE scratch <span class="badge">Temporary</span></h3>
      <label for="bleed-scratch">bleed-card.svg</label>
      <textarea id="bleed-scratch" rows="6" maxlength="8192" spellcheck="false" bind:value={draft.text} disabled={!!busy}></textarea>
      <div class="actions">
        <button disabled={!dirty || !!busy} onclick={() => run({ op: 'save_scratch', base: current.baseline.base, text: current.text })}>Save scratch</button>
        {#if dirty}
          <button disabled={!!busy} onclick={() => { if (scratch) receiveScratch(scratch, true); proposal = null; }}>Discard draft</button>
        {/if}
        <button disabled={!!busy} onclick={() => run({ op: 'snapshot' })}>Refresh</button>
      </div>
    </div>
  {/if}
</section>

<style>
  .bleed-panel { display: grid; gap: 9px; padding: 12px; min-width: 0; font-size: 12px; }
  header, .metadata, .actions { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  h2, h3, p { margin: 0; }
  h2 { font-size: 14px; }
  h3 { font-size: 12px; }
  .badge, .metadata { color: var(--fg-muted, #a7aebf); }
  .badge { font-size: 11px; font-weight: normal; }
  .metadata { overflow-wrap: anywhere; }
  img { display: block; max-width: 100%; height: auto; border-radius: 4px; }
  label { display: inline-flex; align-items: center; gap: 6px; }
  input[type='color'] { width: 26px; height: 24px; padding: 0; border: 0; }
  button { padding: 4px 7px; width: fit-content; max-width: 100%; overflow-wrap: anywhere; }
  textarea, pre { min-width: 0; padding: 6px; font: inherit; font-family: monospace; }
  textarea { box-sizing: border-box; width: 100%; resize: vertical; }
  pre { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 140px; overflow: auto; margin: 0; }
  .review, .scratch { display: grid; gap: 6px; min-width: 0; padding-top: 8px; border-top: 1px solid var(--border, #3c424c); }
  .before { border-inline-start: 2px solid #cf756c; }
  .after { border-inline-start: 2px solid #62a389; }
  .swatch { width: 12px; height: 12px; border: 1px solid #8e96a4; border-radius: 2px; }
  [role='alert'] { color: #ef9c90; overflow-wrap: anywhere; }
</style>
