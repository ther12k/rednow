export interface FileEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
  children?: FileEntry[];
}

export interface WorkspaceListing {
  path: string;
  files: FileEntry[];
}

export interface WorkspaceFile {
  content: string;
  resolved_path: string;
}

export type FileSaveResult =
  | { status: 'saved' }
  | { status: 'conflict'; current_content: string };

export interface GitFileChange {
  path: string;
  status: string;
}

export interface GitStatus {
  branch: string;
  is_clean: boolean;
  changes: GitFileChange[];
}

export interface GitBranch {
  name: string;
  is_current: boolean;
}

export interface GitCommit {
  hash: string;
  short: string;
  author: string;
  date: string;
  message: string;
}

// GitHub (read-only, via gh)
export interface GhInfo {
  installed: boolean;
  authed: boolean;
  user: string | null;
}

export interface GhRepo {
  name_with_owner: string;
  url: string;
}

export interface GhPr {
  number: number;
  title: string;
  state: string;
  url: string;
}

export interface GhPublishResult {
  repo: GhRepo;
  branch: string;
}

export interface WorktreeInfo {
  path: string;
  head: string;
  branch: string;
  is_bare: boolean;
  is_current: boolean;
}

export interface CreateWorktreeResult {
  success: boolean;
  worktree: WorktreeInfo;
  copied_secrets: string[];
}

export interface DevServerConfig {
  label: string;
  command: string;
  framework: string;
}

export interface DevServerInfo {
  id: string;
  command: string;
  phase: 'starting' | 'ready' | 'unverified';
  url: string | null;
  generation: number;
}

export type DevServerTarget = Pick<DevServerInfo, 'id' | 'generation'>;

export interface DevServerSnapshot {
  workspace_path: string;
  servers: DevServerInfo[];
}

export interface DevServerLogEvent {
  id: string;
  workspace_path: string;
  generation: number;
  line: string;
}

export interface DevServerStatusEvent {
  id: string;
  workspace_path: string;
  generation: number;
  phase: DevServerInfo['phase'] | 'stopped';
}

export interface PtyOutputCursor {
  // Output through this sequence in this generation is historical.
  // Earlier generations are stale; later generations are all live.
  generation: number;
  sequence: number;
}

export interface PtySnapshot {
  id: string;
  cwd: string | null;
  generation: number;
  first_sequence: number;
  sequence: number;
  // Chunk i has sequence first_sequence + i.
  output_chunks: string[];
  // Non-null once the process is reaped and the retained output is final.
  exit_code: number | null;
}

export interface PtyOutputEvent {
  id: string;
  data: string;
  generation: number;
  sequence: number;
}

export interface PtyExitEvent {
  id: string;
  generation: number;
  sequence: number;
  exit_code: number;
}

export interface PtyWriteErrorEvent {
  id: string;
  generation: number;
  message: string;
}

export interface AgentProviderInfo {
  name: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  unavailable_reason: string | null;
}

export interface AgentModelInfo {
  provider: string;
  id: string;
  label: string;
  is_default: boolean;
}

export interface AgentApprovalRequest {
  run_id: string;
  request_id: string;
  workspace: string;
  tool_name: string;
  description: string;
  details: string;
  kind: string;
}

export interface AgentRunSnapshot {
  run_id: string;
  conversation_id: string;
  workspace: string;
  provider: string;
  agent_message_id: string;
  content: string;
  output_start: number;
  output_end: number;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  cancel_requested: boolean;
  persistence_error: boolean;
  plan_steps: { id: string; label: string; state: string }[];
  pending_approval: AgentApprovalRequest | null;
}

export interface AgentRuntimeSnapshot {
  active: AgentRunSnapshot | null;
  unsaved: AgentRunSnapshot[];
}

export interface AgentMessage {
  id: string;
  sender: 'user' | 'agent' | 'system';
  content: string;
  timestamp: Date;
  isStreaming?: boolean;
}

export interface DbConversation {
  id: string;
  workspace: string;
  title: string;
  provider: string;
  created_at: number;
  updated_at: number;
}

export interface DbMessage {
  id: string;
  conversation_id: string;
  sender: string;
  content: string;
  created_at: number;
  run_id: string | null;
  run_status: string | null;
  run_provider: string | null;
}

export interface DbMessagePage {
  messages: DbMessage[];
  before: number | null;
}

// Workspace memory notes (injected into agent runs)
export interface MemoryNote {
  id: string;
  workspace: string;
  title: string;
  content: string;
  tags: string;
  created_at: number;
  updated_at: number;
}

// Craft Anything RE engine
export interface CraftRuntimeSnapshot {
  active_tool_count: number;
  active_tools: CraftActiveTool[];
  capturing: boolean;
}

export interface CraftActiveTool {
  id: string;
  tool: string;
  workspace: string;
  stoppable: boolean;
}

export interface CraftInfo {
  installed: boolean;
  path: string | null;
  version: string | null;
}

export interface CraftLogEvent {
  id: string;
  line: string;
}

export interface CraftStatusEvent {
  id: string;
  running: boolean;
  exit_code: number | null;
  tool: string;
}

// Preview capture via craft-anything MCP session
export interface PreviewCaptureEvent {
  request_id: string;
  stage: 'running' | 'done' | 'error' | 'cancelled';
  message: string;
  directory: string | null;
  workspace: string;
}

// Command palette (Wonder: setCommandSurface / onCommandSurface)
export interface PaletteCommand {
  id: string;
  label: string;
  hint?: string;
  keywords?: string;
  action: () => void;
}

// Agent plan tracking (Study -> Build -> Check -> Ready)
export interface AgentPlanStep {
  id: string;
  label: string;
  state: 'pending' | 'active' | 'done';
}

export interface AgentPlanEvent {
  run_id: string;
  steps: AgentPlanStep[];
}
