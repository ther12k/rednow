import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  FileEntry,
  GitStatus,
  WorktreeInfo,
  CreateWorktreeResult,
  DevServerConfig,
  DevServerLogEvent,
  DevServerStatusEvent,
  AgentProviderInfo,
  AgentApprovalRequest,
  DbConversation,
  DbMessage,
} from './types';

export const api = {
  // Workspace
  listFiles: (root: string, maxDepth?: number): Promise<FileEntry[]> =>
    invoke('list_files', { root, maxDepth }),

  readFile: (path: string): Promise<string> =>
    invoke('read_file_content', { path }),

  writeFile: (path: string, content: string): Promise<void> =>
    invoke('write_file_content', { path, content }),

  createEntry: (path: string, isDir: boolean): Promise<void> =>
    invoke('create_file_or_dir', { path, isDir }),

  deleteEntry: (path: string): Promise<void> =>
    invoke('delete_entry', { path }),

  // Git
  getGitStatus: (repoPath: string): Promise<GitStatus> =>
    invoke('get_git_status', { repoPath }),

  getGitDiff: (repoPath: string, filePath?: string): Promise<string> =>
    invoke('get_git_diff', { repoPath, filePath }),

  // Worktree Manager
  listWorktrees: (repoPath: string): Promise<WorktreeInfo[]> =>
    invoke('list_worktrees', { repoPath }),

  listSecretCandidates: (repoPath: string): Promise<string[]> =>
    invoke('list_secret_candidates', { repoPath }),

  createWorktree: (
    repoPath: string,
    branchName: string,
    worktreeName: string,
    copySecrets: boolean
  ): Promise<CreateWorktreeResult> =>
    invoke('create_worktree', { repoPath, branchName, worktreeName, copySecrets }),

  removeWorktree: (repoPath: string, worktreePath: string, force: boolean): Promise<void> =>
    invoke('remove_worktree', { repoPath, worktreePath, force }),

  // Dev Server & Live Preview
  detectDevServers: (workspacePath: string): Promise<DevServerConfig[]> =>
    invoke('detect_dev_servers', { workspacePath }),

  startDevServer: (
    id: string,
    workspacePath: string,
    command: string,
    port: number
  ): Promise<void> =>
    invoke('start_dev_server', { id, workspacePath, command, port }),

  stopDevServer: (id: string): Promise<void> =>
    invoke('stop_dev_server', { id }),

  openExternalUrl: (url: string): Promise<void> =>
    invoke('open_external_url', { url }),

  onDevServerLog: (callback: (payload: DevServerLogEvent) => void): Promise<UnlistenFn> =>
    listen('devserver:log', (event) => callback(event.payload as DevServerLogEvent)),

  onDevServerStatus: (callback: (payload: DevServerStatusEvent) => void): Promise<UnlistenFn> =>
    listen('devserver:status', (event) => callback(event.payload as DevServerStatusEvent)),

  // Terminal PTY
  ptySpawn: (id: string, cwd?: string, cols?: number, rows?: number): Promise<void> =>
    invoke('pty_spawn', { id, cwd, cols: cols || 80, rows: rows || 24 }),

  ptyWrite: (id: string, data: string): Promise<void> =>
    invoke('pty_write', { id, data }),

  ptyResize: (id: string, cols: number, rows: number): Promise<void> =>
    invoke('pty_resize', { id, cols, rows }),

  ptyKill: (id: string): Promise<void> =>
    invoke('pty_kill', { id }),

  onPtyOutput: (callback: (payload: { id: string; data: string }) => void): Promise<UnlistenFn> =>
    listen('pty:output', (event) => callback(event.payload as { id: string; data: string })),

  // Agent Studio
  detectProviders: (): Promise<AgentProviderInfo[]> =>
    invoke('detect_agent_providers'),

  runAgentPrompt: (
    runId: string,
    workspace: string,
    prompt: string,
    provider: string
  ): Promise<void> =>
    invoke('agent_run_prompt', { runId, workspace, prompt, provider }),

  cancelAgent: (): Promise<void> =>
    invoke('agent_cancel'),

  respondApproval: (requestId: string, allowed: boolean): Promise<void> =>
    invoke('agent_respond_approval', { requestId, allowed }),

  onAgentStream: (
    callback: (payload: { run_id: string; chunk: string; is_done: boolean }) => void
  ): Promise<UnlistenFn> =>
    listen('agent:stream', (event) =>
      callback(event.payload as { run_id: string; chunk: string; is_done: boolean })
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

  getMessages: (conversationId: string): Promise<DbMessage[]> =>
    invoke('db_get_messages', { conversationId }),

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

  getRecentWorkspaces: (): Promise<string[]> =>
    invoke('db_get_recent_workspaces'),

  recordWorkspace: (path: string): Promise<void> =>
    invoke('db_record_workspace', { path }),
};
