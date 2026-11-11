<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { api } from '../lib/api';

  let {
    sessionId = 'term-1',
    cwd = '',
  }: {
    sessionId?: string;
    cwd?: string;
  } = $props();

  let termElement: HTMLDivElement;
  let term: Terminal | null = null;
  let fitAddon: FitAddon | null = null;
  let unlisten: (() => void) | null = null;
  let resizeObserver: ResizeObserver | null = null;

  onMount(() => {
    (async () => {
    term = new Terminal({
      theme: {
        background: '#0d0d0d',
        foreground: '#e6edf3',
        cursor: '#6366f1',
        selectionBackground: 'rgba(99, 102, 241, 0.3)',
        black: '#1c1c1c',
        red: '#ff7b72',
        green: '#3fb950',
        yellow: '#d29922',
        blue: '#58a6ff',
        magenta: '#bc8cff',
        cyan: '#39c5cf',
        white: '#d0d7de',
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

    // Listen to backend output from PTY
    unlisten = await api.onPtyOutput((event) => {
      if (event.id === sessionId && term) {
        term.write(event.data);
      }
    });

    // Send user keystrokes to backend PTY
    term.onData((data) => {
      api.ptyWrite(sessionId, data).catch((err) => {
        console.error('Failed to write to pty:', err);
      });
    });

    // Spawn the shell process on backend
    try {
      await api.ptySpawn(sessionId, cwd || undefined, term.cols, term.rows);
    } catch (e) {
      term.writeln(`\r\n\x1b[31m[Rednow PTY Error: ${e}]\x1b[0m\r\n`);
    }

    resizeObserver = new ResizeObserver(() => {
      if (fitAddon && term) {
        fitAddon.fit();
        api.ptyResize(sessionId, term.cols, term.rows).catch(() => {});
      }
    });
    resizeObserver.observe(termElement);
    })();

    return () => {
      resizeObserver?.disconnect();
    };
  });

  onDestroy(() => {
    if (unlisten) unlisten();
    term?.dispose();
    api.ptyKill(sessionId).catch(() => {});
  });
</script>

<div class="terminal-container" bind:this={termElement}></div>

<style>
  .terminal-container {
    width: 100%;
    height: 100%;
    background: var(--bg-app);
    padding: 6px;
    box-sizing: border-box;
    overflow: hidden;
  }
</style>
