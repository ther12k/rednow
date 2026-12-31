import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { ReviewComment } from './reviewBrief.mjs';
import type { ReviewRecord } from './reviewPersistence.mjs';
import type {
  FileEntry,
  WorkspaceListing,
  WorkspaceFile,
  FileSaveResult,
  GitStatus,
  GitBranch,
  GitCommit,
  GhInfo,
  GhRepo,
  GhPr,
  GhPublishResult,
  WorktreeInfo,
  CreateWorktreeResult,
  DevServerConfig,
  DevServerLogEvent,
  DevServerStatusEvent,
  DevServerSnapshot,
  PtyOutputCursor,
  PtySnapshot,
  PtyOutputEvent,
  PtyExitEvent,
  PtyWriteErrorEvent,
  AgentProviderInfo,
  AgentModelInfo,
  AgentApprovalRequest,
  AgentRuntimeSnapshot,
  CraftRuntimeSnapshot,
  CraftInfo,
  CraftLogEvent,
  CraftStatusEvent,
  PreviewCaptureEvent,
  DbConversation,
  DbMessagePage,
  MemoryNote,
} from './types';

export const api = {
  // Workspace
  openWorkspace: (root: string, maxDepth?: number): Promise<WorkspaceListing> =>
    invoke('open_workspace', { root, maxDepth }),

  listFiles: (root: string, maxDepth?: number): Promise<FileEntry[]> =>
    invoke('list_files', { root, maxDepth }),

  readFile: (path: string): Promise<string> =>
    invoke('read_file_content', { path }),

  readWorkspaceFile: (workspace: string, path: string): Promise<WorkspaceFile> =>
    invoke('read_workspace_file', { workspace, path }),

  writeFile: (workspace: string, path: string, content: string, expectedContent: string, expectedResolvedPath: string): Promise<FileSaveResult> =>
    invoke('write_file_content', { workspace, path, content, expectedContent, expectedResolvedPath }),

  createEntry: (workspace: string, path: string, isDir: boolean): Promise<string> =>
    invoke('create_file_or_dir', { workspace, path, isDir }),

  cloneRepository: (url: string, parentDir: string): Promise<string> =>
    invoke('clone_repository', { url, parentDir }),

  deleteEntry: (path: string): Promise<void> =>
    invoke('delete_entry', { path }),

  // Git
  getGitStatus: (repoPath: string): Promise<GitStatus> =>
    invoke('get_git_status', { repoPath }),

  getGitDiff: (repoPath: string, filePath?: string): Promise<string> =>
    invoke('get_git_diff', { repoPath, filePath }),

  watchGitStatus: (repoPath: string, intervalMs?: number): Promise<void> =>
    invoke('watch_git_status', { repoPath, intervalMs }),

  unwatchGitStatus: (repoPath: string): Promise<void> =>
    invoke('unwatch_git_status', { repoPath }),

  onGitChanged: (callback: (payload: { repo_path: string }) => void): Promise<UnlistenFn> =>
    listen('git:changed', (event) => callback(event.payload as { repo_path: string })),

  gitListBranches: (repoPath: string): Promise<GitBranch[]> =>
    invoke('git_list_branches', { repoPath }),

  gitGetLog: (repoPath: string, limit?: number): Promise<GitCommit[]> =>
    invoke('git_get_log', { repoPath, limit }),

  // GitHub via gh
  ghStatus: (): Promise<GhInfo> => invoke('gh_status'),

  ghRepoView: (repoPath: string): Promise<GhRepo | null> =>
    invoke('gh_repo_view', { repoPath }),

  ghListPrs: (repoPath: string, limit?: number): Promise<GhPr[]> =>
    invoke('gh_list_prs', { repoPath, limit }),

  ghPublishRepo: (
    repoPath: string,
    name: string,
    visibility: string,
    description: string,
    expectedBranch: string,
    expectedOid: string
  ): Promise<GhPublishResult> =>
    invoke('gh_publish_repo', {
      repoPath,
      name,
      visibility,
      description,
      expectedBranch,
      expectedOid,
    }),

  // System
  revealInFileManager: (path: string): Promise<void> =>
    invoke('reveal_in_file_manager', { path }),

  showSystemNotification: (title: string, body: string): Promise<void> =>
    invoke('show_system_notification', { title, body }),

  // Worktree Manager
  listWorktrees: (repoPath: string): Promise<WorktreeInfo[]> =>
    invoke('list_worktrees', { repoPath }),

  listSecretCandidates: (repoPath: string): Promise<string[]> =>
    invoke('list_secret_candidates', { repoPath }),

  createWorktree: (
    repoPath: string,
    branchName: string,
    worktreeName: string,
    secretFiles: string[] = []
  ): Promise<CreateWorktreeResult> =>
    invoke('create_worktree', { repoPath, branchName, worktreeName, secretFiles }),

  removeWorktree: (repoPath: string, worktreePath: string, force: boolean): Promise<void> =>
    invoke('remove_worktree', { repoPath, worktreePath, force }),

  revertWorktreeChanges: (worktreePath: string, paths?: string[]): Promise<void> =>
    invoke('revert_worktree_changes', { worktreePath, paths }),

  renameWorktreeBranch: (worktreePath: string, newName: string): Promise<void> =>
    invoke('rename_worktree_branch', { worktreePath, newName }),

  syncWorktree: (worktreePath: string): Promise<string> =>
    invoke('sync_worktree', { worktreePath }),

  // Dev Server & Live Preview
  detectDevServers: (workspacePath: string): Promise<DevServerConfig[]> =>
    invoke('detect_dev_servers', { workspacePath }),

  startDevServer: (
    id: string,
    workspacePath: string,
    command: string
  ): Promise<void> =>
    invoke('start_dev_server', { id, workspacePath, command }),

  stopDevServer: (id: string, workspacePath: string, generation: number): Promise<void> =>
    invoke('stop_dev_server', { id, workspacePath, generation }),

  getDevServerLogs: (id: string, workspacePath: string): Promise<string[]> =>
    invoke('get_dev_server_logs', { id, workspacePath }),

  getDevServerSnapshot: (workspacePath: string): Promise<DevServerSnapshot> =>
    invoke('get_dev_server_snapshot', { workspacePath }),

  listDevServerSnapshots: (): Promise<DevServerSnapshot[]> =>
    invoke('list_dev_server_snapshots'),

  openExternalUrl: (url: string): Promise<void> =>
    invoke('open_external_url', { url }),

  onDevServerLog: (callback: (payload: DevServerLogEvent) => void): Promise<UnlistenFn> =>
    listen('devserver:log', (event) => callback(event.payload as DevServerLogEvent)),

  onDevServerStatus: (callback: (payload: DevServerStatusEvent) => void): Promise<UnlistenFn> =>
    listen('devserver:status', (event) => callback(event.payload as DevServerStatusEvent)),

  // Terminal PTY
  ptySpawn: (id: string, cwd?: string, cols?: number, rows?: number, replaceGeneration?: number): Promise<number> =>
    invoke('pty_spawn', { id, cwd, cols: cols || 80, rows: rows || 24, replaceGeneration }),

  ptyWrite: (id: string, data: string, generation: number): Promise<void> =>
    invoke('pty_write', { id, data, generation }),

  ptyResize: (id: string, cols: number, rows: number, generation: number): Promise<void> =>
    invoke('pty_resize', { id, cols, rows, generation }),

  ptyKill: (id: string, generation: number): Promise<void> =>
    invoke('pty_kill', { id, generation }),

  listPtySessions: (): Promise<string[]> =>
    invoke('list_pty_sessions'),

  getPtyOutputCursor: (id: string): Promise<PtyOutputCursor> =>
    invoke('get_pty_output_cursor', { id }),

  getPtySnapshot: (id: string, afterSequence?: number): Promise<PtySnapshot | null> =>
    invoke('get_pty_snapshot', { id, afterSequence }),

  onPtyOutput: (callback: (payload: PtyOutputEvent) => void): Promise<UnlistenFn> =>
    listen('pty:output', (event) => callback(event.payload as PtyOutputEvent)),

  onPtyExit: (callback: (payload: PtyExitEvent) => void): Promise<UnlistenFn> =>
    listen('pty:exit', (event) => callback(event.payload as PtyExitEvent)),

  onPtyWriteError: (callback: (payload: PtyWriteErrorEvent) => void): Promise<UnlistenFn> =>
    listen<PtyWriteErrorEvent>('pty:write-error', (event) => callback(event.payload)),

  // Agent Studio
  detectProviders: (): Promise<AgentProviderInfo[]> =>
    invoke('detect_agent_providers'),

  listAgentModels: (): Promise<AgentModelInfo[]> =>
    invoke('list_agent_models'),

  runAgentPrompt: (
    runId: string,
    conversationId: string,
    workspace: string,
    prompt: string,
    provider: string,
    model?: string
  ): Promise<void> =>
    invoke('agent_run_prompt', { runId, conversationId, workspace, prompt, provider, model }),

  getAgentRuntimeState: (cursor?: {
    conversation_id: string;
    run_id: string | null;
    byte_offset: number;
  }): Promise<AgentRuntimeSnapshot> =>
    invoke('agent_get_runtime_state', { cursor }),

  cancelAgent: (runId?: string): Promise<void> =>
    invoke('agent_cancel', { runId }),

  respondApproval: (
    requestId: string,
    allowed: boolean,
    remember: boolean
  ): Promise<void> =>
    invoke('agent_respond_approval', { requestId, allowed, remember }),

  onAgentStream: (
    callback: (payload: { run_id: string; conversation_id: string; chunk: string; is_done: boolean }) => void
  ): Promise<UnlistenFn> =>
    listen('agent:stream', (event) =>
      callback(event.payload as { run_id: string; conversation_id: string; chunk: string; is_done: boolean })
    ),

  onAgentPlan: (
    callback: (payload: { run_id: string; steps: { id: string; label: string; state: string }[] }) => void
  ): Promise<UnlistenFn> =>
    listen('agent:plan', (event) =>
      callback(event.payload as { run_id: string; steps: { id: string; label: string; state: string }[] })
    ),

  onApprovalRequest: (
    callback: (payload: AgentApprovalRequest) => void
  ): Promise<UnlistenFn> =>
    listen('agent:approval_request', (event) =>
      callback(event.payload as AgentApprovalRequest)
    ),

  // SQLite Persistence
  listConversations: (workspace: string): Promise<DbConversation[]> =>
    invoke('db_list_conversations', { workspace }),

  createConversation: (
    id: string,
    workspace: string,
    title: string,
    provider: string
  ): Promise<DbConversation> =>
    invoke('db_create_conversation', { id, workspace, title, provider }),

  getMessages: (conversationId: string, before?: number): Promise<DbMessagePage> =>
    invoke('db_get_messages', { conversationId, before }),

  saveMessage: (
    id: string,
    conversationId: string,
    sender: string,
    content: string
  ): Promise<void> =>
    invoke('db_save_message', { id, conversationId, sender, content }),

  deleteConversation: (conversationId: string): Promise<void> =>
    invoke('db_delete_conversation', { conversationId }),

  getSetting: (key: string): Promise<string | null> =>
    invoke('db_get_setting', { key }),

  setSetting: (key: string, value: string): Promise<void> =>
    invoke('db_set_setting', { key, value }),

  getReviewSetting: (key: string): Promise<ReviewRecord> =>
    invoke('db_get_review_setting', { key }),

  compareAndSwapReviewSetting: (key: string, expectedRevision: number, comments: ReviewComment[]): Promise<boolean> =>
    invoke('db_compare_and_swap_review_setting', { key, expectedRevision, comments }),

  getRecentWorkspaces: (): Promise<string[]> =>
    invoke('db_get_recent_workspaces'),

  recordWorkspace: (path: string): Promise<void> =>
    invoke('db_record_workspace', { path }),

  // Craft Anything RE engine
  detectCraftAnything: (): Promise<CraftInfo> =>
    invoke('detect_craft_anything'),

  craftToolRun: (id: string, workspace: string, tool: string, args: string[]): Promise<void> =>
    invoke('craft_tool_run', { id, workspace, tool, args }),

  craftToolStop: (id: string): Promise<void> =>
    invoke('craft_tool_stop', { id }),

  getCraftRuntimeSnapshot: (): Promise<CraftRuntimeSnapshot> =>
    invoke('craft_runtime_snapshot'),

  craftListCommands: (): Promise<string[]> =>
    invoke('craft_list_commands'),

  onCraftLog: (callback: (payload: CraftLogEvent) => void): Promise<UnlistenFn> =>
    listen('craft:log', (event) => callback(event.payload as CraftLogEvent)),

  onCraftStatus: (callback: (payload: CraftStatusEvent) => void): Promise<UnlistenFn> =>
    listen('craft:status', (event) => callback(event.payload as CraftStatusEvent)),

  // Preview capture (craft-anything MCP session)
  previewCapture: (requestId: string, url: string, workspace: string): Promise<void> =>
    invoke('preview_capture', { requestId, url, workspace }),

  cancelPreviewCapture: (requestId: string): Promise<void> =>
    invoke('cancel_preview_capture', { requestId }),

  onPreviewCapture: (callback: (payload: PreviewCaptureEvent) => void): Promise<UnlistenFn> =>
    listen('preview:capture', (event) => callback(event.payload as PreviewCaptureEvent)),

  // Approval policies
  listApprovalPolicies: (workspace: string): Promise<[string, string][]> =>
    invoke('db_list_approval_policies', { workspace }),

  // Workspace memory notes
  listMemoryNotes: (workspace: string): Promise<MemoryNote[]> =>
    invoke('memory_list_notes', { workspace }),

  createMemoryNote: (
    id: string,
    workspace: string,
    title: string,
    content: string,
    tags: string
  ): Promise<MemoryNote> =>
    invoke('memory_create_note', { id, workspace, title, content, tags }),

  updateMemoryNote: (
    id: string,
    workspace: string,
    title: string,
    content: string,
    tags: string
  ): Promise<void> =>
    invoke('memory_update_note', { id, workspace, title, content, tags }),

  deleteMemoryNote: (id: string, workspace: string): Promise<void> =>
    invoke('memory_delete_note', { id, workspace }),
};
