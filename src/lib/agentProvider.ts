import type { AgentRunSnapshot } from './types';

export function agentProviderNotice(run: Pick<AgentRunSnapshot, 'provider'> | null, selectedProvider: string) {
  switch (run?.provider ?? selectedProvider) {
    case 'Claude Code':
      return 'Claude Code manages its own permissions. Rednow approvals do not apply.';
    case 'Rednow Assistant':
      return 'Simulation only. No commands run or files change.';
    default:
      return null;
  }
}
