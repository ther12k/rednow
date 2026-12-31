<script lang="ts">
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { api } from '../lib/api';
  import { replayTerminalSnapshot } from '../lib/terminalReplay';
  import type { PtyExitEvent, PtyOutputEvent } from '../lib/types';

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
  let queuedOutput: PtyOutputEvent[] = [];
  const firstLiveSequence = new Map<number, number>();
  let queuedExit: PtyExitEvent[] = [];
  let pendingOutput = new Map<number, PtyOutputEvent>();
  let queueOverflow = false;
  let gapTimer: ReturnType<typeof setTimeout> | null = null;
  let exitTimer: ReturnType<typeof setTimeout> | null = null;
  let waitingExit: PtyExitEvent | null = null;
  let connectAttempt = 0;
  let resyncing = false;
  let listenersReady = false;
  let subscribing = false;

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
    term?.writeln(`\r\n[Shell exited${code === null ? '' : ` (code ${code})`}. Some jobs may still be running. Select Restart to open a new shell.]\r\n`);
  }

  function drainOutput() {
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
    if (!pendingOutput.size && gapTimer) {
      clearTimeout(gapTimer);
      gapTimer = null;
    } else if (pendingOutput.size && !gapTimer) {
      // If delivery was interrupted or reordered, restore the bounded backend
      // snapshot instead of displaying chunks in the wrong order.
      gapTimer = setTimeout(() => {
        gapTimer = null;
        void resyncOutput();
      }, 250);
    }
  }

  function receiveOutput(event: PtyOutputEvent) {
    if (disposed || event.id !== mountedId) return;
    if (activeGeneration === null) {
      queuedOutput.push(event);
      // Keep the live boundary even if the bounded event queue drops its chunk.
      const first = firstLiveSequence.get(event.generation) ?? event.sequence;
      firstLiveSequence.set(event.generation, Math.min(first, event.sequence));
      if (queuedOutput.length > 256) {
        queuedOutput.shift();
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
      queuedExit.push(event);
      if (queuedExit.length > 16) queuedExit.shift();
      return;
    }
    if (event.generation !== activeGeneration) return;
    if (event.sequence <= lastSequence) {
      showExit(event.exit_code);
    } else {
      lifecycle = 'stopping';
      waitingExit = event;
      if (exitTimer) clearTimeout(exitTimer);
      exitTimer = setTimeout(() => showExit(event.exit_code), 500);
    }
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
        if (!waitingExit) showExit(null);
        return;
      }
      if (snapshot.generation !== generation) {
        lifecycle = 'error';
        showError('This terminal session was replaced. Select Restart to reconnect.');
        return;
      }
      // These bytes have never reached xterm. Append without resetting its
      // parser unless the bounded buffer has actually lost part of the stream.
      if (snapshot.first_sequence > lastSequence + 1) {
        term?.write('', () => term?.reset());
      }
      term?.write(snapshot.output_chunks.join(''));
      lastSequence = snapshot.sequence;
      for (const sequence of pendingOutput.keys()) {
        if (sequence <= lastSequence) pendingOutput.delete(sequence);
      }
    } catch (e) {
      if (!disposed && attempt === connectAttempt) showError(`Could not restore terminal output: ${e}`);
    } finally {
      if (attempt === connectAttempt) {
        resyncing = false;
        if (isCurrent() && lifecycle !== 'error') drainOutput();
      }
    }
  }

  async function connect() {
    if (disposed || !term || !listenersReady) return;
    const attempt = ++connectAttempt;
    lifecycle = 'connecting';
    activeGeneration = null;
    resyncing = false;
    lastSequence = 0;
    pendingOutput.clear();
    queuedOutput = [];
    firstLiveSequence.clear();
    queuedExit = [];
    queueOverflow = false;
    waitingExit = null;
    if (gapTimer) clearTimeout(gapTimer);
    if (exitTimer) clearTimeout(exitTimer);
    gapTimer = null;
    exitTimer = null;
    term.write('', () => term?.reset());

    try {
      let spawnedGeneration: number | null = null;
      let snapshot = await api.getPtySnapshot(mountedId);
      if (disposed || attempt !== connectAttempt) return;
      if (!snapshot) {
        try {
          spawnedGeneration = await api.ptySpawn(mountedId, mountedCwd || undefined, term.cols, term.rows);
        } catch (spawnError) {
          // Another view may have created the same workspace session between
          // our lookup and spawn. Attach only if it really exists now.
          snapshot = await api.getPtySnapshot(mountedId);
          if (!snapshot) throw spawnError;
        }
        if (disposed || attempt !== connectAttempt) return;
        snapshot ??= await api.getPtySnapshot(mountedId);
      }
      if (disposed || attempt !== connectAttempt) return;
      if (!snapshot) {
        const exit = queuedExit.reduce<PtyExitEvent | null>(
          (latest, event) => !latest || event.generation > latest.generation ? event : latest, null
        );
        if (exit) {
          activeGeneration = exit.generation;
          for (const event of queuedOutput.filter((event) => event.generation === exit.generation).sort((a, b) => a.sequence - b.sequence)) {
            term.write(event.data);
            lastSequence = event.sequence;
          }
          receiveExit(exit);
        } else {
          showExit(null);
        }
        return;
      }

      activeGeneration = snapshot.generation;
      lastSequence = snapshot.sequence;
      sessionCwd = snapshot.cwd ?? '';
      lifecycle = 'running';
      // A freshly spawned shell is all live. On reattachment, only mute the
      // prefix before the first live event seen while the snapshot was pending.
      const liveStart = firstLiveSequence.get(snapshot.generation) ?? snapshot.sequence + 1;
      const historyLength = snapshot.generation === spawnedGeneration
        ? 0
        : Math.max(0, liveStart - snapshot.first_sequence);
      if (historyLength > 0) {
        replayTerminalSnapshot(term, snapshot.output_chunks.slice(0, historyLength).join(''));
      }
      term.write(snapshot.output_chunks.slice(historyLength).join(''));
      for (const event of queuedOutput) receiveOutput(event);
      queuedOutput = [];
      firstLiveSequence.clear();
      const exit = queuedExit.find((event) => event.generation === activeGeneration);
      queuedExit = [];
      if (exit) receiveExit(exit);
      else if (queueOverflow) void resyncOutput();
      if (lifecycle === 'running') {
        fitAddon?.fit();
        void api.ptyResize(mountedId, term.cols, term.rows, activeGeneration).catch(() => {});
      }
    } catch (e) {
      if (!disposed && attempt === connectAttempt) {
        lifecycle = 'error';
        showError(String(e));
      }
    }
  }

  async function setupListeners() {
    if (disposed || subscribing) return;
    subscribing = true;
    unlistenOutput?.();
    unlistenExit?.();
    unlistenWriteError?.();
    unlistenOutput = null;
    unlistenExit = null;
    unlistenWriteError = null;
    listenersReady = false;
    try {
      const stopOutput = await api.onPtyOutput(receiveOutput);
      if (disposed) { stopOutput(); return; }
      unlistenOutput = stopOutput;
      const stopExit = await api.onPtyExit(receiveExit);
      if (disposed) { stopExit(); return; }
      unlistenExit = stopExit;
      const stopWriteError = await api.onPtyWriteError(({ id, generation, message }) => {
        if (!disposed && id === mountedId && generation === activeGeneration) showError(message);
      });
      if (disposed) { stopWriteError(); return; }
      unlistenWriteError = stopWriteError;
      listenersReady = true;
      // Subscribe before querying to avoid losing output during reattachment.
      await connect();
    } catch (e) {
      if (!disposed) {
        lifecycle = 'error';
        showError(`Could not subscribe to terminal events: ${e}`);
      }
    } finally {
      subscribing = false;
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
        exitTimer = setTimeout(() => showExit(null), 1000);
      }
    } catch (e) {
      if (!disposed && activeGeneration === generation) {
        showError(String(e));
        if (lifecycle === 'stopping') {
          const snapshot = await api.getPtySnapshot(mountedId).catch(() => null);
          if (!disposed && activeGeneration === generation) {
            if (snapshot?.generation === generation) lifecycle = 'running';
            else showExit(null);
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

    void setupListeners();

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
      <button onclick={() => listenersReady ? connect() : setupListeners()}>Restart</button>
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
