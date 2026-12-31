<script lang="ts">
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { api } from '../lib/api';
  import { replayTerminalSnapshot } from '../lib/terminalReplay';
  import type { PtyExitEvent, PtyOutputCursor, PtyOutputEvent, PtySnapshot } from '../lib/types';

  let {
    sessionId = 'term-1',
    cwd = '',
  }: {
    sessionId?: string;
    cwd?: string;
  } = $props();

  type TerminalLifecycle = 'connecting' | 'running' | 'stopping' | 'exited' | 'error';

  let termElement: HTMLDivElement;
  let lifecycle = $state<TerminalLifecycle>('connecting');
  let sessionCwd = $state('');
  let term: Terminal | null = null;
  let fitAddon: FitAddon | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let unlistenOutput: (() => void) | null = null;
  let unlistenExit: (() => void) | null = null;
  let unlistenWriteError: (() => void) | null = null;
  let disposed = false;
  let mountedId = '';
  let mountedCwd = '';
  let activeGeneration: number | null = null;
  let lastSequence = 0;
  const queuedOutput = new Map<string, PtyOutputEvent>();
  let queuedExit: PtyExitEvent[] = [];
  const pendingOutput = new Map<number, PtyOutputEvent>();
  let outputCursor: PtyOutputCursor | null = null;
  let queueOverflow = false;
  let gapTimer: ReturnType<typeof setTimeout> | null = null;
  let exitTimer: ReturnType<typeof setTimeout> | null = null;
  let waitingExit: PtyExitEvent | null = null;
  let connectAttempt = 0;
  let resyncing = false;
  let listenersReady = false;

  function showError(message: string) {
    term?.writeln(`\r\n\x1b[31m[Rednow PTY: ${message}]\x1b[0m\r\n`);
  }

  function showExit(code: number | null) {
    if (lifecycle === 'exited') return;
    lifecycle = 'exited';
    if (gapTimer) clearTimeout(gapTimer);
    if (exitTimer) clearTimeout(exitTimer);
    gapTimer = null;
    exitTimer = null;
    waitingExit = null;
    term?.writeln(`\x18\r\n[Shell exited${code === null ? '' : ` (code ${code})`}. Some jobs may still be running. Select Restart to open a new shell.]\r\n`);
  }

  function drainOutput() {
    if (lifecycle === 'exited') return;
    while (pendingOutput.has(lastSequence + 1)) {
      const event = pendingOutput.get(lastSequence + 1)!;
      pendingOutput.delete(event.sequence);
      lastSequence = event.sequence;
      term?.write(event.data);
    }
    if (waitingExit && lastSequence >= waitingExit.sequence) {
      showExit(waitingExit.exit_code);
      return;
    }
    if (pendingOutput.size || waitingExit) {
      // If delivery was interrupted or reordered, restore the bounded backend
      // snapshot instead of displaying chunks in the wrong order.
      if (!gapTimer && !resyncing) {
        gapTimer = setTimeout(() => {
          gapTimer = null;
          void resyncOutput();
        }, 250);
      }
    } else if (gapTimer) {
      clearTimeout(gapTimer);
      gapTimer = null;
    }
  }

  function receiveOutput(event: PtyOutputEvent) {
    if (disposed || event.id !== mountedId) return;
    if (activeGeneration === null) {
      if (outputCursor && (event.generation < outputCursor.generation ||
          (event.generation === outputCursor.generation && event.sequence <= outputCursor.sequence))) return;
      queuedOutput.set(`${event.generation}:${event.sequence}`, event);
      if (queuedOutput.size > 256) {
        queuedOutput.delete(queuedOutput.keys().next().value!);
        queueOverflow = true;
      }
      return;
    }
    if (event.generation !== activeGeneration || event.sequence <= lastSequence || lifecycle === 'exited') return;
    pendingOutput.set(event.sequence, event);
    // While a snapshot is in flight, keep newer chunks until it is applied.
    if (!resyncing) drainOutput();
  }

  function receiveExit(event: PtyExitEvent) {
    if (disposed || event.id !== mountedId) return;
    if (activeGeneration === null) {
      if (outputCursor && event.generation < outputCursor.generation) return;
      queuedExit.push(event);
      if (queuedExit.length > 16) queuedExit.shift();
      return;
    }
    if (event.generation !== activeGeneration || lifecycle === 'exited') return;
    if (event.sequence <= lastSequence) {
      showExit(event.exit_code);
    } else {
      lifecycle = 'stopping';
      waitingExit = event;
      if (!resyncing) drainOutput();
    }
  }

  function appendLive(first: number, last: number, data: string) {
    // CAN cancels a partial escape sequence across lost bytes without erasing
    // visible output or re-parsing bytes that have already generated replies.
    if (first > lastSequence + 1) term?.write('\x18');
    term?.write(data);
    lastSequence = last;
  }

  function applySnapshot(snapshot: PtySnapshot, historyThrough = 0) {
    // The snapshot may have truncated bytes still held by the listener.
    for (const sequence of [...pendingOutput.keys()].sort((a, b) => a - b)) {
      if (sequence >= snapshot.first_sequence) break;
      const { data } = pendingOutput.get(sequence)!;
      appendLive(sequence, sequence, data);
    }
    const historyLength = Math.min(snapshot.output_chunks.length,
      Math.max(0, historyThrough - snapshot.first_sequence + 1));
    if (historyLength > 0 && term) {
      replayTerminalSnapshot(term, snapshot.output_chunks.slice(0, historyLength).join(''));
      lastSequence = snapshot.first_sequence + historyLength - 1;
    }
    if (snapshot.sequence > lastSequence) {
      appendLive(snapshot.first_sequence + historyLength, snapshot.sequence,
        snapshot.output_chunks.slice(historyLength).join(''));
    }
    for (const sequence of pendingOutput.keys()) {
      if (sequence <= lastSequence) pendingOutput.delete(sequence);
    }
    if (snapshot.exit_code !== null) showExit(snapshot.exit_code);
  }

  async function resyncOutput() {
    const generation = activeGeneration;
    const attempt = connectAttempt;
    const isCurrent = () => !disposed && attempt === connectAttempt && lifecycle !== 'exited';
    if (generation === null || resyncing || !isCurrent()) return;
    resyncing = true;
    try {
      const snapshot = await api.getPtySnapshot(mountedId, lastSequence);
      if (!isCurrent()) return;
      if (!snapshot) {
        showExit(waitingExit?.exit_code ?? null);
        return;
      }
      if (snapshot.generation !== generation) {
        if (waitingExit) {
          showExit(waitingExit.exit_code);
        } else {
          lifecycle = 'error';
          showError('This terminal session was replaced. Select Restart to reconnect.');
        }
        return;
      }
      applySnapshot(snapshot);
    } catch (e) {
      if (isCurrent()) {
        showError(`Could not restore terminal output: ${e}`);
        if (waitingExit) showExit(waitingExit.exit_code);
      }
    } finally {
      if (attempt === connectAttempt) {
        resyncing = false;
        if (isCurrent() && lifecycle !== 'error') drainOutput();
      }
    }
  }

  async function connect(restart = false) {
    if (disposed || !term) return;
    const restartGeneration = restart && lifecycle === 'exited' ? activeGeneration : null;
    const attempt = ++connectAttempt;
    const isCurrent = () => !disposed && attempt === connectAttempt;
    lifecycle = 'connecting';
    activeGeneration = null;
    resyncing = false;
    lastSequence = 0;
    pendingOutput.clear();
    queuedOutput.clear();
    outputCursor = null;
    queuedExit = [];
    queueOverflow = false;
    waitingExit = null;
    if (gapTimer) clearTimeout(gapTimer);
    if (exitTimer) clearTimeout(exitTimer);
    gapTimer = null;
    exitTimer = null;
    const reset = new Promise<void>((done) => {
      // xterm's reset() leaves the escape parser mid-sequence. Cancel any
      // partial sequence, issue RIS, and make the cursor visible explicitly.
      term?.write('\x18\x1bc\x1b[?25h', done);
    });

    try {
      // Take the boundary before any listener can observe live output, then
      // keep this attempt's buffers through registration and snapshot lookup.
      const cursor = await api.getPtyOutputCursor(mountedId);
      if (!isCurrent()) return;
      outputCursor = cursor;
      if (!listenersReady) await setupListeners(isCurrent);
      if (!isCurrent()) return;

      const historyThrough = (generation: number) =>
        generation === cursor.generation ? cursor.sequence : 0;
      const latestExit = (minGeneration: number) => queuedExit.reduce<PtyExitEvent | null>(
        (latest, event) => event.generation >= minGeneration &&
          (!latest || event.generation > latest.generation) ? event : latest, null
      );
      let spawnedGeneration: number | null = null;
      let restartError: unknown;
      let snapshot = await api.getPtySnapshot(mountedId);
      if (!isCurrent()) return;
      const replaceGeneration = snapshot && snapshot.generation === restartGeneration && snapshot.exit_code !== null
        ? snapshot.generation : undefined;
      if (replaceGeneration !== undefined || (!snapshot && !latestExit(cursor.generation))) {
        try {
          spawnedGeneration = await api.ptySpawn(mountedId, mountedCwd || undefined, term.cols, term.rows, replaceGeneration);
          snapshot = null;
        } catch (spawnError) {
          // Another view may have started a generation (which may already
          // have exited). The backend never replaces it on a stale spawn.
          if (!isCurrent()) return;
          snapshot = await api.getPtySnapshot(mountedId);
          if (!snapshot) throw spawnError;
          if (snapshot.generation === replaceGeneration) restartError = spawnError;
        }
        if (!isCurrent()) return;
        snapshot ??= await api.getPtySnapshot(mountedId);
      }
      // Keep onData inactive until queued writes from the old view are drained.
      await reset;
      if (!isCurrent()) return;
      if (!snapshot) {
        const exit = latestExit(spawnedGeneration ?? cursor.generation);
        if (exit) {
          activeGeneration = exit.generation;
          lastSequence = historyThrough(exit.generation);
          const output = [...queuedOutput.values()].filter((event) => event.generation === exit.generation);
          for (const event of output.sort((a, b) => a.sequence - b.sequence)) {
            if (event.sequence > lastSequence && event.sequence <= exit.sequence) {
              appendLive(event.sequence, event.sequence, event.data);
            }
          }
          queuedOutput.clear();
          queuedExit = [];
          receiveExit(exit);
        } else {
          showExit(null);
        }
        return;
      }

      activeGeneration = snapshot.generation;
      sessionCwd = snapshot.cwd ?? '';
      lifecycle = 'running';
      const historical = historyThrough(activeGeneration);
      for (const event of queuedOutput.values()) {
        if (event.generation === activeGeneration && event.sequence > historical) {
          pendingOutput.set(event.sequence, event);
        }
      }
      queuedOutput.clear();
      applySnapshot(snapshot, historical);
      if (restartError) showError(String(restartError));
      const exit = queuedExit.find((event) => event.generation === activeGeneration);
      queuedExit = [];
      if (exit) receiveExit(exit);
      drainOutput();
      if (queueOverflow) void resyncOutput();
      if (lifecycle === 'running') {
        fitAddon?.fit();
        void api.ptyResize(mountedId, term.cols, term.rows, activeGeneration).catch(() => {});
      }
    } catch (e) {
      if (isCurrent()) {
        lifecycle = 'error';
        showError(String(e));
      }
    }
  }

  async function setupListeners(isCurrent: () => boolean) {
    unlistenOutput?.();
    unlistenExit?.();
    unlistenWriteError?.();
    unlistenOutput = null;
    unlistenExit = null;
    unlistenWriteError = null;
    try {
      const stopOutput = await api.onPtyOutput(receiveOutput);
      if (!isCurrent()) { stopOutput(); return; }
      unlistenOutput = stopOutput;
      const stopExit = await api.onPtyExit(receiveExit);
      if (!isCurrent()) { stopExit(); return; }
      unlistenExit = stopExit;
      const stopWriteError = await api.onPtyWriteError(({ id, generation, message }) => {
        if (!disposed && id === mountedId && generation === activeGeneration) showError(message);
      });
      if (!isCurrent()) { stopWriteError(); return; }
      unlistenWriteError = stopWriteError;
      listenersReady = true;
    } catch (e) {
      throw new Error(`Could not subscribe to terminal events: ${e}`);
    }
  }

  async function endSession() {
    const generation = activeGeneration;
    if (disposed || lifecycle !== 'running' || generation === null) return;
    if (!window.confirm('End this terminal shell? Its foreground job will be interrupted where supported, but background, detached, or signal-ignoring commands may keep running.')) return;
    lifecycle = 'stopping';
    try {
      await api.ptyKill(mountedId, generation);
      if (!disposed && activeGeneration === generation && lifecycle === 'stopping' && !exitTimer) {
        // The exit event carries the final output sequence; this is only a
        // fallback if the event cannot be delivered.
        exitTimer = setTimeout(() => {
          exitTimer = null;
          void resyncOutput();
        }, 1000);
      }
    } catch (e) {
      if (!disposed && activeGeneration === generation) {
        showError(String(e));
        if (lifecycle === 'stopping') {
          await resyncOutput();
          if (!disposed && activeGeneration === generation && lifecycle === 'stopping' && !waitingExit) {
            lifecycle = 'running';
          }
        }
      }
    }
  }

  onMount(() => {
    // Freeze both values for this view. A changed prop must never redirect a
    // delayed write or cleanup to a different workspace's live shell.
    mountedCwd = cwd;
    mountedId = `pty:${JSON.stringify([mountedCwd, sessionId])}`;
    sessionCwd = mountedCwd;
    term = new Terminal({
      theme: {
        background: '#0d0d0d', foreground: '#e6edf3', cursor: '#6366f1',
        selectionBackground: 'rgba(99, 102, 241, 0.3)', black: '#1c1c1c',
        red: '#ff7b72', green: '#3fb950', yellow: '#d29922', blue: '#58a6ff',
        magenta: '#bc8cff', cyan: '#39c5cf', white: '#d0d7de',
      },
      fontFamily: 'JetBrains Mono, Fira Code, monospace',
      fontSize: 12.5,
      lineHeight: 1.4,
      cursorBlink: true,
      cursorStyle: 'bar',
      scrollback: 5000,
    });
    fitAddon = new FitAddon();
    term.loadAddon(fitAddon);
    term.open(termElement);
    fitAddon.fit();
    term.onData((data) => {
      const generation = activeGeneration;
      if (lifecycle === 'running' && generation !== null) {
        void api.ptyWrite(mountedId, data, generation).catch((error) => {
          if (!disposed && generation === activeGeneration) showError(String(error));
        });
      }
    });
    resizeObserver = new ResizeObserver(() => {
      if (!disposed && fitAddon && term) {
        fitAddon.fit();
        const generation = activeGeneration;
        if (lifecycle === 'running' && generation !== null) {
          void api.ptyResize(mountedId, term.cols, term.rows, generation).catch(() => {});
        }
      }
    });
    resizeObserver.observe(termElement);

    void connect();

    return () => {
      disposed = true;
      connectAttempt++;
      if (gapTimer) clearTimeout(gapTimer);
      if (exitTimer) clearTimeout(exitTimer);
      resizeObserver?.disconnect();
      unlistenOutput?.();
      unlistenExit?.();
      unlistenWriteError?.();
      term?.dispose();
      term = null;
      // Hiding or remounting only detaches this view; the backend owns the PTY.
    };
  });
</script>

<div class="terminal-panel">
  <div class="terminal-toolbar">
    <span class="terminal-location" title={sessionCwd || 'Default shell directory'}>{sessionCwd || 'Default shell directory'}</span>
    <span class="terminal-status" aria-live="polite">{lifecycle}</span>
    {#if lifecycle === 'running'}
      <button onclick={endSession}>End Session</button>
    {:else if lifecycle === 'exited' || lifecycle === 'error'}
      <button onclick={() => void connect(true)}>Restart</button>
    {/if}
  </div>
  <div class="terminal-container" bind:this={termElement}></div>
</div>

<style>
  .terminal-panel {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
    min-height: 0;
    background: var(--bg-app);
  }
  .terminal-toolbar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 3px 8px;
    font-size: 11px;
    color: var(--text-muted);
  }
  .terminal-location {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .terminal-status { text-transform: capitalize; }
  .terminal-toolbar button { color: var(--text-main); }
  .terminal-container {
    flex: 1;
    min-height: 0;
    width: 100%;
    padding: 6px;
    box-sizing: border-box;
    overflow: hidden;
  }
</style>
