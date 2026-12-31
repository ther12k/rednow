import type { PreviewCaptureEvent } from './types';

/**
 * Capture progress outlives the Preview pane. The backend runs one capture at
 * a time, and completion must not be lost when the user closes or reopens the
 * pane mid-capture. The listener is registered once for the app's lifetime and
 * writes into this shared state; Preview instances only read it.
 */
export const captureState = $state<{
  requestWorkspace: string | null;
  requestId: string | null;
  accepted: boolean;
  cancelling: boolean;
  cancelError: string | null;
  lastEvent: PreviewCaptureEvent | null;
  inspectDir: string;
}>({
  requestWorkspace: null,
  requestId: null,
  accepted: false,
  cancelling: false,
  cancelError: null,
  lastEvent: null,
  inspectDir: '',
});

type UnlistenFn = () => void;

let unlisten: UnlistenFn | null = null;

export function startCaptureTracking(
  listen: (handler: (payload: PreviewCaptureEvent) => void) => Promise<UnlistenFn>
) {
  if (unlisten) return;
  void listen((payload) => {
    const ownerWorkspace = captureState.requestWorkspace;
    if (!ownerWorkspace || payload.workspace !== ownerWorkspace || payload.request_id !== captureState.requestId) return;

    captureState.lastEvent = payload;
    if (payload.stage === 'done' && payload.directory) {
      captureState.inspectDir = payload.directory;
    }
    if (payload.stage !== 'running') {
      captureState.requestWorkspace = null;
      captureState.requestId = null;
      captureState.accepted = false;
      captureState.cancelling = false;
      captureState.cancelError = null;
    }
  }).then((stop) => {
    unlisten = stop;
  });
}

export function stopCaptureTracking() {
  if (unlisten) {
    unlisten();
    unlisten = null;
  }
}
