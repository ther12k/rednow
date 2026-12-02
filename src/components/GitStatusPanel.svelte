<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';
  import type { GitStatus, GitBranch, GitCommit, GhInfo, GhRepo, GhPr, GhPublishResult } from '../lib/types';

  let {
    workspacePath = '',
    onSelectFile,
  }: {
    workspacePath: string;
    onSelectFile: (path: string) => void;
  } = $props();

  let gitStatus = $state<GitStatus | null>(null);
  let branches = $state<GitBranch[]>([]);
  let commits = $state<GitCommit[]>([]);
  let ghInfo = $state<GhInfo | null>(null);
  let ghRepo = $state<GhRepo | null>(null);
  let ghPrs = $state<GhPr[]>([]);
  let ghPrsError = $state(false);
  let showPublish = $state(false);
  let publishName = $state('');
  let publishVisibility = $state<'private' | 'public'>('private');
  let publishDesc = $state('');
  let publishBusy = $state(false);
  let publishError = $state<string | null>(null);
  let justPublished = $state<GhPublishResult | null>(null);
  let activeDiff = $state<string | null>(null);
  let selectedFile = $state<string | null>(null);
  let loading = $state(false);

  let refreshRequest = 0;

  export async function refresh() {
    const repoPath = workspacePath;
    const request = ++refreshRequest;
    if (!repoPath) {
      loading = false;
      gitStatus = null;
      branches = [];
      commits = [];
      ghInfo = null;
      ghRepo = null;
      ghPrs = [];
      ghPrsError = false;
      return;
    }
    loading = true;
    gitStatus = null;
    branches = [];
    commits = [];
    ghInfo = null;
    ghRepo = null;
    ghPrs = [];
    ghPrsError = false;

    try {
      const status = await api.getGitStatus(repoPath);
      const [nextBranches, nextCommits, nextGhInfo, nextGhRepo] = await Promise.all([
        api.gitListBranches(repoPath).catch(() => []),
        api.gitGetLog(repoPath, 10).catch(() => []),
        api.ghStatus().catch(() => null),
        api.ghRepoView(repoPath).catch(() => null),
      ]);
      if (request !== refreshRequest || repoPath !== workspacePath) return;

      gitStatus = status;
      branches = nextBranches;
      commits = nextCommits;
      ghInfo = nextGhInfo;
      ghRepo = nextGhRepo;

      if (nextGhRepo) {
        try {
          const nextPrs = await api.ghListPrs(repoPath, 15);
          if (request !== refreshRequest || repoPath !== workspacePath) return;
          ghPrs = nextPrs;
        } catch {
          if (request === refreshRequest && repoPath === workspacePath) ghPrsError = true;
        }
      }
    } catch (e) {
      if (request === refreshRequest && repoPath === workspacePath) {
        console.error('Failed to get git status:', e);
      }
    } finally {
      if (request === refreshRequest && repoPath === workspacePath) loading = false;
    }
  }

  let unlistenGitChanged: (() => void) | null = null;

  onMount(() => {
    let active = true;
    void refresh();

    // Live status: refresh whenever the watched repo's status digest changes.
    // Unsubscribe immediately if the panel closes while the async listener is registering.
    void api.onGitChanged((payload) => {
      if (active && payload.repo_path === workspacePath) void refresh();
    }).then((unlisten) => {
      if (active) unlistenGitChanged = unlisten;
      else unlisten();
    }).catch((error) => {
      if (active) console.error('Failed to subscribe to Git status changes:', error);
    });

    return () => {
      active = false;
      refreshRequest++;
      // Leaving the panel invalidates any in-flight publish preparation.
      publishGeneration++;
      publishBusy = false;
      unlistenGitChanged?.();
      unlistenGitChanged = null;
    };
  });

  $effect(() => {
    // Capture the path: teardown must unwatch the repo this effect started,
    // not whatever workspacePath points at when cleanup runs.
    const repoPath = workspacePath;
    if (repoPath) {
      api.watchGitStatus(repoPath).catch(() => {});
      refresh();
      return () => {
        api.unwatchGitStatus(repoPath).catch(() => {});
      };
    }
  });

  async function showDiff(filePath: string) {
    selectedFile = filePath;
    try {
      activeDiff = await api.getGitDiff(workspacePath, filePath);
    } catch (e) {
      activeDiff = `Error loading diff: ${e}`;
    }
  }

  function openPublishCard() {
    showPublish = true;
    publishError = null;
    // Default to the folder name, sanitized to gh's allowed charset
    publishName = (workspacePath.split('/').pop() || 'repo')
      .replace(/[^a-zA-Z0-9._-]/g, '-')
      .slice(0, 100);
  }

  // Invalidated by Cancel, tab close, or a workspace switch. A stale
  // preparation result must not open a confirmation the user already left.
  let publishGeneration = 0;

  function cancelPublishPrep() {
    publishGeneration++;
    publishBusy = false;
    showPublish = false;
    publishError = null;
  }

  async function publish() {
    if (publishBusy) return;
    const generation = ++publishGeneration;
    publishBusy = true;
    publishError = null;
    try {
      const repoPath = workspacePath;
      const [status, history] = await Promise.all([
        api.getGitStatus(repoPath),
        api.gitGetLog(repoPath, 1),
      ]);
      if (generation !== publishGeneration || repoPath !== workspacePath) {
        return;
      }
      const expectedBranch = status.branch;
      const expectedOid = history[0]?.hash;
      if (!expectedOid || expectedBranch === 'HEAD' || expectedBranch === 'detached') {
        publishError = 'Refresh Git status and check out a branch before publishing.';
        return;
      }

      const confirmed = confirm(
        `Create a ${publishVisibility} GitHub repository '${publishName}' from '${repoPath}' and push branch '${expectedBranch}' at ${expectedOid.slice(0, 12)}?`
      );
      if (!confirmed || generation !== publishGeneration) return;

      justPublished = await api.ghPublishRepo(
        repoPath,
        publishName,
        publishVisibility,
        publishDesc,
        expectedBranch,
        expectedOid
      );
      if (generation !== publishGeneration) return;
      showPublish = false;
      await refresh();
    } catch (e) {
      if (generation === publishGeneration) publishError = String(e);
    } finally {
      if (generation === publishGeneration) publishBusy = false;
    }
  }

  function getStatusColor(status: string): string {
    if (status.includes('M')) return 'var(--amber)';
    if (status.includes('A') || status.includes('?')) return 'var(--green)';
    if (status.includes('D')) return 'var(--red)';
    return 'var(--blue)';
  }
</script>

<div class="git-panel">
  <div class="git-header">
    <div class="branch-badge">
      <span class="git-icon">🌿</span>
      <span class="branch-name">{gitStatus?.branch || 'main'}</span>
    </div>

    <div class="header-actions">
      <button
        class="btn-refresh"
        onclick={() => api.revealInFileManager(workspacePath).catch(console.error)}
        title="Reveal workspace in file manager"
      >
        📂
      </button>
      <button class="btn-refresh" onclick={refresh} disabled={loading} title="Refresh Git Status">
        🔄
      </button>
    </div>
  </div>

  {#if branches.length > 0}
    <div class="section">
      <div class="changes-title">BRANCHES ({branches.length})</div>
      {#each branches as branch}
        <div class="branch-row" class:current={branch.is_current}>
          <span class="branch-marker">{branch.is_current ? '●' : '○'}</span>
          <span class="branch-label">{branch.name}</span>
        </div>
      {/each}
    </div>
  {/if}

  <div class="changes-list">
    <div class="changes-title">
      CHANGES ({gitStatus?.changes.length || 0})
    </div>

    {#if gitStatus && gitStatus.changes.length > 0}
      {#each gitStatus.changes as change}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="change-row"
          class:selected={selectedFile === change.path}
          onclick={() => showDiff(change.path)}
          ondblclick={() => onSelectFile(workspacePath + '/' + change.path)}
        >
          <span class="status-badge" style="color: {getStatusColor(change.status)}">
            {change.status}
          </span>
          <span class="file-path">{change.path}</span>
        </div>
      {/each}
    {:else}
      <div class="empty-state">
        ✨ Working directory clean
      </div>
    {/if}
  </div>

  {#if commits.length > 0}
    <div class="section">
      <div class="changes-title">RECENT COMMITS</div>
      {#each commits as commit}
        <div class="commit-row" title="{commit.hash} — {commit.author}, {commit.date}">
          <span class="commit-hash">{commit.short}</span>
          <span class="commit-msg">{commit.message}</span>
        </div>
      {/each}
    </div>
  {/if}

  {#if ghRepo && ghRepo.name_with_owner}
    <div class="section">
      <div class="changes-title">
        GITHUB{ghInfo?.user ? ` · ${ghInfo.user}` : ''}
      </div>
      <div class="gh-repo" title={ghRepo.url}>{ghRepo.name_with_owner}</div>
      {#if ghPrsError}
        <div class="gh-empty">
          Couldn't load pull requests. Check your gh login and connection, then refresh.
        </div>
      {:else if ghPrs.length > 0}
        {#each ghPrs as pr}
          <a
            class="pr-row"
            href={pr.url}
            onclick={(e) => {
              e.preventDefault();
              api.openExternalUrl(pr.url).catch(console.error);
            }}
            title={pr.url}
          >
            <span class="pr-number">#{pr.number}</span>
            <span class="pr-title">{pr.title}</span>
          </a>
        {/each}
      {:else}
        <div class="gh-empty">No open pull requests</div>
      {/if}
    </div>
  {:else if ghInfo?.authed}
    <div class="section">
      <div class="changes-title">GITHUB · {ghInfo.user}</div>
      {#if justPublished}
        <div class="gh-published">
          ✅ Published <strong>{justPublished.repo.name_with_owner}</strong>
          (branch {justPublished.branch})
          <a
            class="pr-row gh-link"
            href={justPublished.repo.url}
            onclick={(e) => {
              e.preventDefault();
              api.openExternalUrl(justPublished!.repo.url).catch(console.error);
            }}
          >Open on GitHub ↗</a>
        </div>
      {:else if showPublish}
        <div class="publish-card">
          <label class="field-label" for="pub-name">Repository name</label>
          <input id="pub-name" type="text" bind:value={publishName} />
          <label class="field-label" for="pub-vis">Visibility</label>
          <select id="pub-vis" bind:value={publishVisibility}>
            <option value="private">Private</option>
            <option value="public">Public</option>
          </select>
          <label class="field-label" for="pub-desc">Description (optional)</label>
          <input id="pub-desc" type="text" bind:value={publishDesc} />
          {#if publishError}
            <div class="gh-error">{publishError}</div>
          {/if}
          <div class="pub-actions">
            <button class="btn-cancel" onclick={cancelPublishPrep}>Cancel</button>
            <button class="btn-publish" onclick={publish} disabled={publishBusy || !publishName.trim()}>
              {publishBusy ? 'Publishing…' : `Create & push ${gitStatus?.branch}`}
            </button>
          </div>
        </div>
      {:else}
        <div class="gh-empty">
          No GitHub remote for this workspace.
          <button class="btn-linklike" onclick={openPublishCard}>Publish to GitHub…</button>
        </div>
      {/if}
    </div>
  {/if}

  {#if activeDiff !== null}
    <div class="diff-viewer">
      <div class="diff-header">
        <span>Diff: {selectedFile}</span>
        <button onclick={() => activeDiff = null}>✕</button>
      </div>
      <pre class="diff-content">{activeDiff || '(No changes in diff)'}</pre>
    </div>
  {/if}
</div>

<style>
  .git-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-surface);
  }

  .git-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .branch-badge {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size: 12px;
    color: var(--text-main);
  }

  .btn-refresh {
    font-size: 12px;
    opacity: 0.7;
    transition: opacity 0.15s;
  }

  .btn-refresh:hover {
    opacity: 1;
  }

  .header-actions {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .section {
    padding: 8px 8px 4px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .branch-row {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px;
    border-radius: 4px;
    font-size: 12px;
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .branch-row.current {
    color: var(--text-main);
    font-weight: 600;
  }

  .branch-marker {
    font-size: 8px;
    color: var(--accent);
  }

  .commit-row {
    display: flex;
    align-items: baseline;
    gap: 6px;
    padding: 3px 8px;
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
  }

  .commit-hash {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--amber);
    flex-shrink: 0;
  }

  .commit-msg {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .gh-repo {
    padding: 3px 8px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-main);
  }

  .pr-row {
    display: flex;
    align-items: baseline;
    gap: 6px;
    padding: 3px 8px;
    border-radius: 4px;
    font-size: 12px;
    color: var(--text-muted);
    text-decoration: none;
    cursor: pointer;
    overflow: hidden;
  }

  .pr-row:hover {
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .pr-number {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--accent);
    flex-shrink: 0;
  }

  .pr-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .gh-empty {
    padding: 3px 8px 6px;
    font-size: 12px;
    color: var(--text-faint);
    line-height: 1.5;
  }

  .gh-published {
    padding: 3px 8px 6px;
    font-size: 12px;
    color: var(--text-main);
    line-height: 1.6;
  }

  .gh-link {
    display: inline;
    padding: 0;
    color: var(--accent);
  }

  .publish-card {
    padding: 6px 8px;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .field-label {
    font-size: 10.5px;
    color: var(--text-muted);
    margin-top: 2px;
  }

  .publish-card input,
  .publish-card select {
    padding: 3px 8px;
    font-size: 12px;
  }

  .gh-error {
    margin-top: 4px;
    padding: 6px 8px;
    background: var(--accent-faint);
    border-radius: 4px;
    color: var(--red);
    font-size: 11px;
    line-height: 1.4;
    word-break: break-word;
  }

  .pub-actions {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 6px;
  }

  .btn-cancel {
    padding: 3px 10px;
    border-radius: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .btn-publish {
    padding: 3px 12px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 600;
  }

  .btn-publish:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .btn-linklike {
    color: var(--accent);
    font-size: 12px;
    padding: 0;
    text-decoration: underline;
  }

  .changes-list {
    flex: 1;
    overflow-y: auto;
    padding: 8px;
  }

  .changes-title {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-faint);
    letter-spacing: 0.5px;
    margin-bottom: 6px;
    padding-left: 4px;
  }

  .change-row {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 8px;
    border-radius: 4px;
    cursor: pointer;
    font-size: 12px;
    color: var(--text-muted);
    transition: background 0.15s;
  }

  .change-row:hover {
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .change-row.selected {
    background: var(--accent-faint);
    color: var(--text-main);
  }

  .status-badge {
    font-family: var(--font-mono);
    font-weight: 700;
    width: 18px;
    text-align: center;
    font-size: 11px;
  }

  .file-path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .empty-state {
    padding: 16px 8px;
    color: var(--text-faint);
    font-size: 12px;
    text-align: center;
  }

  .diff-viewer {
    max-height: 200px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
  }

  .diff-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 4px 8px;
    font-size: 11px;
    color: var(--text-faint);
    border-bottom: 1px solid var(--border-subtle);
  }

  .diff-content {
    margin: 0;
    padding: 8px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.4;
    color: var(--text-main);
  }
</style>
