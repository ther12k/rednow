import type { Terminal } from '@xterm/xterm';

export function replayTerminalSnapshot(term: Pick<Terminal, 'options' | 'reset' | 'write'>, output: string) {
  let previousDisableStdin: boolean | undefined;
  // Bracket the replay in xterm's write queue. Live writes on either side
  // must still be able to answer queries, even if they're already queued.
  term.write('', () => {
    term.reset();
    previousDisableStdin = term.options.disableStdin;
    term.options.disableStdin = true;
  });
  term.write(output, () => {
    term.options.disableStdin = previousDisableStdin;
  });
}
