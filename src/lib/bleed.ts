import { invoke, isTauri } from '@tauri-apps/api/core';

type Base = { hash: string; revision: number };
export type Scratch = { text: string; base: Base };
export type ScratchDraft = { text: string; baseline: Scratch };
export type Design = {
  revision: number;
  fill: string;
  inspection: { digest: string; png: string } | null;
  can_undo: boolean;
};

type Request =
  | { op: 'status' | 'snapshot' | 'inspect' | 'cancel' }
  | { op: 'reopen' | 'review_import' | 'undo'; revision: number }
  | { op: 'prepare_edit'; revision: number; fill: string }
  | { op: 'apply_edit' | 'apply_import'; review: number }
  | { op: 'save_scratch'; base: Base; text: string };

export type Reply =
  | { kind: 'status'; data: { enabled: boolean } }
  | { kind: 'snapshot'; data: { design: Design | null; scratch: Scratch } }
  | { kind: 'edit'; data: { review: number; before: string; after: string } }
  | { kind: 'import'; data: { review: number; before: Scratch; after: string } }
  | { kind: 'scratch'; data: Scratch }
  | { kind: 'cancelled' };

export const bleedRequest = (request: Request): Promise<Reply> =>
  invoke('plugin:bleed|request', { request });

export async function bleedEnabled(): Promise<boolean> {
  if (!isTauri()) return false;
  const reply = await bleedRequest({ op: 'status' });
  return reply.kind === 'status' && reply.data.enabled;
}
